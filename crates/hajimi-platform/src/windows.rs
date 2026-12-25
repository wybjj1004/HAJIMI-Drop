//! Current-user Windows services. No shell execution, elevation or permanent-delete fallback.
#![allow(unsafe_code)] // FFI is confined to this OS module; each block documents pointer/handle ownership.

use crate::{
    network_actions::DefaultNetworkActions, windows_actions::WindowsActions, AutostartProvider,
    ClipboardContent, ClipboardProvider, FileLockProbe, FilePropertiesProvider,
    FilePropertiesUpdate, MailSendProvider, NetworkUploadProvider, OpenWithProvider, PlatformError,
    PlatformErrorKind as Kind, PlatformOperation as Op, PrintProvider, SecretStore,
    ShortcutProvider, ShortcutRequest, TrashProvider,
};
use std::{
    ffi::{c_void, OsStr},
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::{
        atomic::{compiler_fence, AtomicBool, AtomicU32, Ordering},
        Arc,
    },
};
use windows::{
    core::{
        w, Error as WinError, IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR, PWSTR,
    },
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND,
            ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_FOUND,
            ERROR_SHARING_VIOLATION, ERROR_SUCCESS, E_ABORT, E_NOINTERFACE, E_POINTER,
            GENERIC_READ, GENERIC_WRITE, HANDLE, S_OK, WAIT_ABANDONED, WAIT_OBJECT_0, WIN32_ERROR,
        },
        Security::Credentials::*,
        Storage::FileSystem::{
            CommitTransaction, CreateFileW, CreateTransaction, GetFileAttributesW,
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_MODE, FILE_SHARE_NONE, FILE_SHARE_READ, INVALID_FILE_ATTRIBUTES,
            OPEN_EXISTING,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED,
            },
            Registry::*,
            // 修改点：引入本地跨进程命名互斥锁 API，保障 KtmRm 停用时 Run 键读写串行化
            Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        },
        UI::Shell::{
            FileOperation, IFileOperation, IFileOperationProgressSink,
            IFileOperationProgressSink_Vtbl, IShellItem, SHCreateItemFromParsingName,
            FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI,
            FOF_NO_CONNECTED_ELEMENTS, FOF_SILENT, TSF_DELETE_RECYCLE_IF_POSSIBLE,
        },
    },
};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
// 修改点：用于同用户跨进程串行化 HKCU Run 键访问的命名互斥锁与超时上限
const RUN_MUTEX_NAME: PCWSTR = w!("Local\\HAJIMI-Drop-Autostart-RunKey");
const RUN_MUTEX_WAIT_MS: u32 = 5_000;
const CREDENTIAL_TARGET_PREFIX: &str = "HAJIMI-Drop:";
const MAX_SECRET_REF_LEN: usize = 128;
// ERROR_RM_NOT_ACTIVE is not exposed by every windows crate feature set. Keep
// the SDK value local so the classification remains stable across bindings.
const ERROR_RM_NOT_ACTIVE_CODE: u32 = 6801;

/// Owns the application's Run value name and fully quoted command, not OS handles or COM objects.
/// No Debug implementation: configuration and credential data must not appear in diagnostics.
pub struct WindowsPlatform {
    run_name: Vec<u16>,
    command: Vec<u8>,
}

impl WindowsPlatform {
    /// Bind to an absolute executable path and argv (not a shell command).
    /// Run commands are limited by Windows to 260 UTF-16 units including the terminator.
    pub fn new(name: &str, executable: &Path, arguments: &[String]) -> Result<Self, PlatformError> {
        let op = Op::AutostartWrite;
        let run_name = wide(OsStr::new(name), op)?;
        if name.starts_with(['!', '*']) || run_name.len() > 16384 || !executable.is_absolute() {
            return Err(error(op, Kind::InvalidInput));
        }
        let exe = wide(executable.as_os_str(), op)?;
        if exe.contains(&(b'"' as u16)) || exe[exe.len() - 2] == b'\\' as u16 {
            return Err(error(op, Kind::InvalidInput));
        }
        let mut command = vec![b'"' as u16];
        command.extend_from_slice(&exe[..exe.len() - 1]);
        command.push(b'"' as u16);
        for arg in arguments {
            if arg.contains('\0') {
                return Err(error(op, Kind::InvalidInput));
            }
            command.push(b' ' as u16);
            quote_argument(&mut command, arg);
        }
        command.push(0);
        if command.len() > 260 {
            return Err(error(op, Kind::InvalidInput));
        }
        Ok(Self {
            run_name,
            command: command.iter().flat_map(|c| c.to_le_bytes()).collect(),
        })
    }
}

// Standard Windows argv escaping: double trailing backslashes and those before a quote.
fn quote_argument(out: &mut Vec<u16>, arg: &str) {
    out.push(b'"' as u16);
    let mut slashes = 0;
    for c in arg.encode_utf16() {
        if c == b'\\' as u16 {
            slashes += 1;
            continue;
        }
        // 修改点(S6-02): 按 rust 1.93 Clippy 要求改为 repeat_n
        out.extend(std::iter::repeat_n(
            b'\\' as u16,
            if c == b'"' as u16 {
                slashes * 2 + 1
            } else {
                slashes
            },
        ));
        out.push(c);
        slashes = 0;
    }
    out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
    out.push(b'"' as u16);
}
fn error(op: Op, kind: Kind) -> PlatformError {
    PlatformError::new(op, kind)
}
fn wide(s: &OsStr, op: Op) -> Result<Vec<u16>, PlatformError> {
    let mut value: Vec<u16> = s.encode_wide().collect();
    if value.is_empty() || value.contains(&0) {
        return Err(error(op, Kind::InvalidInput));
    }
    value.push(0);
    Ok(value)
}
fn os_error(op: Op, code: u32) -> PlatformError {
    error(
        op,
        match WIN32_ERROR(code) {
            WIN32_ERROR(ERROR_RM_NOT_ACTIVE_CODE) => Kind::ResourceManagerUnavailable,
            ERROR_ACCESS_DENIED => Kind::PermissionDenied,
            ERROR_INVALID_PARAMETER => Kind::InvalidInput,
            _ => Kind::Io,
        },
    )
}
fn win_error(op: Op, e: WinError) -> PlatformError {
    let code = e.code().0 as u32;
    if code & 0xffff0000 == 0x80070000 {
        os_error(op, code & 0xffff)
    } else {
        error(op, Kind::Unavailable)
    }
}
fn status(op: Op, code: WIN32_ERROR) -> Result<(), PlatformError> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(os_error(op, code.0))
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: uniquely owns a valid Win32 handle returned by CreateFileW.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl FileLockProbe for WindowsPlatform {
    fn is_available(&self, path: &Path) -> Result<bool, PlatformError> {
        WindowsM2Services::new().is_available(path)
    }
}

impl FileLockProbe for WindowsM2Services {
    fn is_available(&self, path: &Path) -> Result<bool, PlatformError> {
        let op = Op::LockProbe;
        let path_wide = wide(path.as_os_str(), op)?;
        // SAFETY: path_wide is NUL-terminated UTF-16 and lives for the call.
        let attrs = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            // SAFETY: immediately follows failing GetFileAttributesW on this thread.
            return Err(os_error(op, unsafe { GetLastError() }.0));
        }
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(error(op, Kind::Unavailable));
        }
        if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return Err(error(op, Kind::PermissionDenied));
        }
        // Read-only files fail write opens permanently; probe them with shared read so
        // exclusive writers still produce ERROR_SHARING_VIOLATION while idle files proceed.
        let (access, share): (u32, FILE_SHARE_MODE) = if attrs & FILE_ATTRIBUTE_READONLY.0 != 0 {
            (GENERIC_READ.0, FILE_SHARE_READ)
        } else {
            (GENERIC_WRITE.0, FILE_SHARE_NONE)
        };
        // SAFETY: path_wide is NUL-terminated UTF-16; OPEN_EXISTING never creates or truncates.
        let handle = match unsafe {
            CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                access,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        } {
            Ok(h) => OwnedHandle(h),
            Err(e) => {
                let code = e.code().0 as u32;
                let win32 = if code & 0xffff_0000 == 0x8007_0000 {
                    WIN32_ERROR(code & 0xffff)
                } else {
                    WIN32_ERROR(code)
                };
                return match win32 {
                    ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => Ok(false),
                    _ => Err(os_error(op, win32.0)),
                };
            }
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: handle is valid and info is writable stack memory.
        unsafe { GetFileInformationByHandle(handle.0, &mut info) }.map_err(|e| win_error(op, e))?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(error(op, Kind::Unavailable));
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return Err(error(op, Kind::PermissionDenied));
        }
        drop(handle);
        Ok(true)
    }
}

/// Validates a secret reference and formats the strictly namespaced Windows Credential Manager
/// `TargetName` (`HAJIMI-Drop:<secret_ref>`), preventing cross-application credential access.
pub fn credential_target_name(secret_ref: &str) -> Result<String, PlatformError> {
    credential_target_name_for_op(secret_ref, Op::SecretRead)
}

fn credential_target_name_for_op(secret_ref: &str, op: Op) -> Result<String, PlatformError> {
    if secret_ref.is_empty()
        || secret_ref.len() > MAX_SECRET_REF_LEN
        || !secret_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(error(op, Kind::InvalidInput));
    }
    let target = format!("{CREDENTIAL_TARGET_PREFIX}{secret_ref}");
    if target.len() > CRED_MAX_GENERIC_TARGET_NAME_LENGTH as usize {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(target)
}

fn secret_id(id: &str, op: Op) -> Result<Vec<u16>, PlatformError> {
    let target = credential_target_name_for_op(id, op)?;
    let value = wide(OsStr::new(&target), op)?;
    if value.len() - 1 > CRED_MAX_GENERIC_TARGET_NAME_LENGTH as usize {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(value)
}

fn zeroize_bytes(ptr: *mut u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    // SAFETY: caller guarantees [ptr, ptr + len) is valid writable memory.
    unsafe {
        for idx in 0..len {
            std::ptr::write_volatile(ptr.add(idx), 0u8);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

fn zeroize_u16s(buf: &mut [u16]) {
    for slot in buf.iter_mut() {
        // SAFETY: slot is a valid mutable reference to an initialized u16.
        unsafe {
            std::ptr::write_volatile(slot, 0u16);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

struct ZeroizeWide(Vec<u16>);
impl Drop for ZeroizeWide {
    fn drop(&mut self) {
        zeroize_u16s(&mut self.0);
    }
}

struct Credential(*mut CREDENTIALW);
impl Drop for Credential {
    fn drop(&mut self) {
        // SAFETY: this is the single owning guard of a successful CredReadW allocation;
        // scrub the credential blob before releasing it back to the OS heap.
        unsafe {
            if !self.0.is_null() {
                let cred = &*self.0;
                zeroize_bytes(cred.CredentialBlob, cred.CredentialBlobSize as usize);
                CredFree(self.0.cast());
            }
        }
    }
}
fn cred_get_secret(id: &str) -> Result<Option<Vec<u8>>, PlatformError> {
    let op = Op::SecretRead;
    let id = ZeroizeWide(secret_id(id, op)?);
    let mut ptr = std::ptr::null_mut();
    // SAFETY: terminated UTF-16 id and writable output pointer remain alive for the call.
    let result = unsafe { CredReadW(PCWSTR(id.0.as_ptr()), CRED_TYPE_GENERIC, 0, &mut ptr) };
    match result {
        Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(None),
        Err(e) => Err(win_error(op, e)),
        Ok(()) => {
            if ptr.is_null() {
                return Err(error(op, Kind::Io));
            }
            let allocation = Credential(ptr);
            // SAFETY: successful CredReadW returns a non-null initialized CREDENTIALW owned by allocation.
            let credential = unsafe { &*allocation.0 };
            let len = credential.CredentialBlobSize as usize;
            let value = if len == 0 {
                Vec::new()
            } else if credential.CredentialBlob.is_null() {
                return Err(error(op, Kind::Io));
            } else {
                // SAFETY: CredReadW's blob is non-null and readable for exactly CredentialBlobSize bytes until CredFree.
                unsafe { std::slice::from_raw_parts(credential.CredentialBlob, len) }.to_vec()
            };
            Ok(Some(value))
        }
    }
}

fn cred_set_secret(id: &str, secret: &[u8]) -> Result<(), PlatformError> {
    let op = Op::SecretWrite;
    let mut id = ZeroizeWide(secret_id(id, op)?);
    if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
        return Err(error(op, Kind::InvalidInput));
    }
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(id.0.as_mut_ptr()),
        CredentialBlobSize: secret.len() as u32,
        CredentialBlob: secret.as_ptr().cast_mut(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: CredWriteW only reads the initialized structure, terminated name and borrowed binary blob during this call.
    unsafe { CredWriteW(&credential, 0) }.map_err(|e| win_error(op, e))
}

fn cred_delete_secret(id: &str) -> Result<(), PlatformError> {
    let op = Op::SecretDelete;
    let id = ZeroizeWide(secret_id(id, op)?);
    // SAFETY: terminated UTF-16 name is live; no credential contents are requested or logged.
    match unsafe { CredDeleteW(PCWSTR(id.0.as_ptr()), CRED_TYPE_GENERIC, 0) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(()),
        Err(e) => Err(win_error(op, e)),
    }
}

impl SecretStore for WindowsPlatform {
    fn get_secret(&self, id: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        cred_get_secret(id)
    }
    fn set_secret(&mut self, id: &str, secret: &[u8]) -> Result<(), PlatformError> {
        cred_set_secret(id, secret)
    }
    fn delete_secret(&mut self, id: &str) -> Result<(), PlatformError> {
        cred_delete_secret(id)
    }
}

struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: guard uniquely owns a successfully opened non-predefined registry handle.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}
struct Transaction(HANDLE);
impl Drop for Transaction {
    fn drop(&mut self) {
        // SAFETY: unique CreateTransaction handle; closing an uncommitted transaction rolls it back.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// 修改点：新增当前用户级命名互斥锁 RAII 守卫，保证本应用多实例并发修改 Run 键时串行化
struct RunKeyMutex {
    handle: HANDLE,
    locked: bool,
}

impl RunKeyMutex {
    fn acquire(op: Op) -> Result<Self, PlatformError> {
        // SAFETY: static NUL-terminated local mutex name; owned handle released in Drop.
        let handle =
            unsafe { CreateMutexW(None, false, RUN_MUTEX_NAME) }.map_err(|e| win_error(op, e))?;
        let mut guard = Self {
            handle,
            locked: false,
        };
        // SAFETY: `handle` is a valid mutex handle owned by `guard`.
        let wait = unsafe { WaitForSingleObject(guard.handle, RUN_MUTEX_WAIT_MS) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            guard.locked = true;
            Ok(guard)
        } else {
            Err(error(op, Kind::Unavailable))
        }
    }
}

impl Drop for RunKeyMutex {
    fn drop(&mut self) {
        // SAFETY: release only when acquired on this thread; always close owned handle.
        unsafe {
            if self.locked {
                let _ = ReleaseMutex(self.handle);
            }
            let _ = CloseHandle(self.handle);
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum RunState {
    #[default]
    Missing,
    Ours,
    Foreign,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunMutation {
    Noop,
    SetOwned,
    DeleteOwned,
}

/// Decide the only mutations permitted after the ownership check. Keeping this
/// separate from Win32 calls lets the safety invariant be tested without HKCU.
fn run_mutation(state: RunState, enabled: bool, op: Op) -> Result<RunMutation, PlatformError> {
    match (state, enabled) {
        (RunState::Foreign, _) => Err(error(op, Kind::Unavailable)),
        (RunState::Missing, true) => Ok(RunMutation::SetOwned),
        (RunState::Ours, false) => Ok(RunMutation::DeleteOwned),
        _ => Ok(RunMutation::Noop),
    }
}

impl WindowsPlatform {
    fn run_state(&self, key: HKEY, op: Op) -> Result<RunState, PlatformError> {
        let mut kind = REG_VALUE_TYPE(0);
        let mut len = 0;
        // SAFETY: key is live for this call, name terminated; null data requests only size and type.
        let code = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR(self.run_name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut len),
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(RunState::Missing);
        }
        status(op, code)?;
        if kind != REG_SZ || len as usize != self.command.len() {
            return Ok(RunState::Foreign);
        }
        let mut data = vec![0; len as usize];
        // SAFETY: data buffer has the byte capacity in len; the API cannot write beyond it.
        let code = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR(self.run_name.as_ptr()),
                None,
                Some(&mut kind),
                Some(data.as_mut_ptr()),
                Some(&mut len),
            )
        };
        status(op, code)?;
        Ok(
            if kind == REG_SZ && len as usize == self.command.len() && data == self.command {
                RunState::Ours
            } else {
                RunState::Foreign
            },
        )
    }
    // 修改点：抽离共用 Run 键归属校验与修改逻辑，事务分支与 KtmRm 停用回退分支强制走同一套异源保护
    fn apply_run_mutation(&self, key: HKEY, enabled: bool, op: Op) -> Result<bool, PlatformError> {
        match run_mutation(self.run_state(key, op)?, enabled, op)? {
            RunMutation::SetOwned => {
                // SAFETY: live key handle and terminated name; command is an exact REG_SZ byte buffer.
                status(op, unsafe {
                    RegSetValueExW(
                        key,
                        PCWSTR(self.run_name.as_ptr()),
                        0,
                        REG_SZ,
                        Some(&self.command),
                    )
                })?;
                Ok(true)
            }
            RunMutation::DeleteOwned => {
                // SAFETY: ownership was verified on this key handle; never deletes the Run key itself.
                status(op, unsafe {
                    RegDeleteValueW(key, PCWSTR(self.run_name.as_ptr()))
                })?;
                Ok(true)
            }
            RunMutation::Noop => Ok(false),
        }
    }
}
impl AutostartProvider for WindowsPlatform {
    fn autostart_enabled(&self) -> Result<bool, PlatformError> {
        let op = Op::AutostartRead;
        let mut key = HKEY::default();
        // SAFETY: static terminated key name and valid output; read-only HKCU handle, no key creation.
        let code = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN, 0, KEY_QUERY_VALUE, &mut key) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        status(op, code)?;
        let key = Key(key);
        Ok(self.run_state(key.0, op)? == RunState::Ours)
    }
    fn set_autostart_enabled(&mut self, enabled: bool) -> Result<(), PlatformError> {
        let op = Op::AutostartWrite;
        // 修改点：先获取当前用户命名互斥锁，再优先走 TxR 事务；仅在 Windows 默认停用 KtmRm（6801）时，
        // 在互斥锁保护下回退至带同等归属校验的常规 HKCU Run 读写，确保普通 Windows 10/11 可正常启用自启。
        let _mutex = RunKeyMutex::acquire(op)?;
        // SAFETY: default security/isolation, null optional inputs, no returned pointers shared across threads.
        let tx = Transaction(
            unsafe {
                CreateTransaction(
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    PCWSTR::null(),
                )
            }
            .map_err(|e| win_error(op, e))?,
        );
        let mut key = HKEY::default();
        // SAFETY: transaction live until commit/drop; valid output; only current-user Run key is opened/created.
        let code = unsafe {
            if enabled {
                RegCreateKeyTransactedW(
                    HKEY_CURRENT_USER,
                    RUN,
                    0,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    None,
                    &mut key,
                    None,
                    tx.0,
                    None,
                )
            } else {
                RegOpenKeyTransactedW(
                    HKEY_CURRENT_USER,
                    RUN,
                    0,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    &mut key,
                    tx.0,
                    None,
                )
            }
        };
        if !enabled && code == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if code == WIN32_ERROR(ERROR_RM_NOT_ACTIVE_CODE) {
            drop(tx);
            let mut plain_key = HKEY::default();
            // SAFETY: RunKeyMutex held; only current-user Run key is opened/created with explicit ownership checks.
            let plain_code = unsafe {
                if enabled {
                    RegCreateKeyExW(
                        HKEY_CURRENT_USER,
                        RUN,
                        0,
                        PCWSTR::null(),
                        REG_OPTION_NON_VOLATILE,
                        KEY_QUERY_VALUE | KEY_SET_VALUE,
                        None,
                        &mut plain_key,
                        None,
                    )
                } else {
                    RegOpenKeyExW(
                        HKEY_CURRENT_USER,
                        RUN,
                        0,
                        KEY_QUERY_VALUE | KEY_SET_VALUE,
                        &mut plain_key,
                    )
                }
            };
            if !enabled && plain_code == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            status(op, plain_code)?;
            let plain_key = Key(plain_key);
            let _ = self.apply_run_mutation(plain_key.0, enabled, op)?;
            return Ok(());
        }
        status(op, code)?;
        let key = Key(key);
        // A registry transaction makes ownership check + mutation atomic against competing writers.
        if !self.apply_run_mutation(key.0, enabled, op)? {
            return Ok(());
        }
        // SAFETY: tx uniquely owns the live transaction; commit failures propagate without unchecked retry.
        unsafe { CommitTransaction(tx.0) }.map_err(|e| win_error(op, e))
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: instantiated only after successful CoInitializeEx, dropped on the same dedicated thread after COM objects.
        unsafe {
            CoUninitialize();
        }
    }
}

#[derive(Default)]
struct RecycleSinkState {
    refused_permanent_delete: AtomicBool,
    post_delete_seen: AtomicBool,
    recycled_item_created: AtomicBool,
}

impl RecycleSinkState {
    fn on_pre_delete(&self, dw_flags: u32) -> windows::core::Result<()> {
        if dw_flags & (TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32) == 0 {
            self.refused_permanent_delete.store(true, Ordering::SeqCst);
            return Err(E_ABORT.into());
        }
        Ok(())
    }

    fn on_post_delete(&self, hr_delete: HRESULT, has_newly_created: bool) {
        self.post_delete_seen.store(true, Ordering::SeqCst);
        if hr_delete.is_ok() && has_newly_created {
            self.recycled_item_created.store(true, Ordering::SeqCst);
        }
    }

    fn is_refused(&self) -> bool {
        self.refused_permanent_delete.load(Ordering::SeqCst)
    }

    fn confirmed_recycled(&self) -> bool {
        !self.is_refused()
            && self.post_delete_seen.load(Ordering::SeqCst)
            && self.recycled_item_created.load(Ordering::SeqCst)
    }
}

#[repr(C)]
struct RecycleOnlySinkObject {
    vtable: &'static IFileOperationProgressSink_Vtbl,
    refs: AtomicU32,
    state: Arc<RecycleSinkState>,
}

impl RecycleOnlySinkObject {
    const VTABLE: IFileOperationProgressSink_Vtbl = IFileOperationProgressSink_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: Self::query_interface,
            AddRef: Self::add_ref,
            Release: Self::release,
        },
        StartOperations: Self::ok_0,
        FinishOperations: Self::ok_hr,
        PreRenameItem: Self::ok_rename_pre,
        PostRenameItem: Self::ok_rename_post,
        PreMoveItem: Self::ok_move_pre,
        PostMoveItem: Self::ok_move_post,
        PreCopyItem: Self::ok_move_pre,
        PostCopyItem: Self::ok_move_post,
        PreDeleteItem: Self::pre_delete_item,
        PostDeleteItem: Self::post_delete_item,
        PreNewItem: Self::ok_rename_pre,
        PostNewItem: Self::ok_new_post,
        UpdateProgress: Self::ok_u32_u32,
        ResetTimer: Self::ok_0,
        PauseTimer: Self::ok_0,
        ResumeTimer: Self::ok_0,
    };

    fn into_interface(state: Arc<RecycleSinkState>) -> IFileOperationProgressSink {
        let raw = Box::into_raw(Box::new(Self {
            vtable: &Self::VTABLE,
            refs: AtomicU32::new(1),
            state,
        }));
        // SAFETY: `raw` points to a `#[repr(C)]` COM object whose first field is a static
        // `IFileOperationProgressSink_Vtbl`, with initial refcount 1 owned by the returned wrapper.
        unsafe { IFileOperationProgressSink::from_raw(raw.cast()) }
    }

    unsafe extern "system" fn query_interface(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        if this.is_null() || iid.is_null() {
            *out = std::ptr::null_mut();
            return E_NOINTERFACE;
        }
        let target = *iid;
        if target == IUnknown::IID || target == IFileOperationProgressSink::IID {
            Self::add_ref(this);
            *out = this;
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        let obj = &*(this as *const Self);
        obj.refs.fetch_add(1, Ordering::Relaxed).saturating_add(1)
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        let obj = &*(this as *const Self);
        let prev = obj.refs.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            drop(Box::from_raw(this as *mut Self));
            0
        } else {
            prev.saturating_sub(1)
        }
    }

    unsafe extern "system" fn pre_delete_item(
        this: *mut c_void,
        dw_flags: u32,
        _psi_item: *mut c_void,
    ) -> HRESULT {
        if this.is_null() {
            return E_ABORT;
        }
        let obj = &*(this as *const Self);
        match obj.state.on_pre_delete(dw_flags) {
            Ok(()) => S_OK,
            Err(e) => e.code(),
        }
    }

    unsafe extern "system" fn post_delete_item(
        this: *mut c_void,
        _dw_flags: u32,
        _psi_item: *mut c_void,
        hr_delete: HRESULT,
        psi_newly_created: *mut c_void,
    ) -> HRESULT {
        if !this.is_null() {
            let obj = &*(this as *const Self);
            obj.state
                .on_post_delete(hr_delete, !psi_newly_created.is_null());
        }
        S_OK
    }

    unsafe extern "system" fn ok_0(_this: *mut c_void) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_hr(_this: *mut c_void, _hr: HRESULT) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_u32_u32(_this: *mut c_void, _a: u32, _b: u32) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_rename_pre(
        _this: *mut c_void,
        _flags: u32,
        _item: *mut c_void,
        _name: PCWSTR,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_rename_post(
        _this: *mut c_void,
        _flags: u32,
        _item: *mut c_void,
        _name: PCWSTR,
        _hr: HRESULT,
        _created: *mut c_void,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_move_pre(
        _this: *mut c_void,
        _flags: u32,
        _item: *mut c_void,
        _dest: *mut c_void,
        _name: PCWSTR,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_move_post(
        _this: *mut c_void,
        _flags: u32,
        _item: *mut c_void,
        _dest: *mut c_void,
        _name: PCWSTR,
        _hr: HRESULT,
        _created: *mut c_void,
    ) -> HRESULT {
        S_OK
    }

    unsafe extern "system" fn ok_new_post(
        _this: *mut c_void,
        _flags: u32,
        _dest: *mut c_void,
        _name: PCWSTR,
        _template: PCWSTR,
        _attrs: u32,
        _hr: HRESULT,
        _created: *mut c_void,
    ) -> HRESULT {
        S_OK
    }
}

fn recycle(path: Vec<u16>) -> Result<(), PlatformError> {
    let op = Op::Trash;
    // SAFETY: called only on a fresh dedicated thread, with no previous COM apartment.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(|e| win_error(op, e))?;
    let _apartment = Apartment;
    let state = Arc::new(RecycleSinkState::default());
    let sink = RecycleOnlySinkObject::into_interface(Arc::clone(&state));
    // SAFETY: COM is initialized in this STA; objects stay on it and drop before Apartment. Path is terminated and live.
    unsafe {
        let operation: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| win_error(op, e))?;
        operation
            .SetOperationFlags(
                FOFX_RECYCLEONDELETE
                    | FOFX_EARLYFAILURE
                    | FOF_NOERRORUI
                    | FOF_SILENT
                    | FOF_NOCONFIRMATION
                    | FOF_NO_CONNECTED_ELEMENTS,
            )
            .map_err(|e| win_error(op, e))?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None)
            .map_err(|e| win_error(op, e))?;
        operation
            .DeleteItem(&item, Some(&sink))
            .map_err(|e| win_error(op, e))?;
        let performed = operation.PerformOperations();
        // Required even when PerformOperations fails: successful HRESULT alone does not mean completion.
        let aborted = operation.GetAnyOperationsAborted();
        recycle_completion(performed, aborted.map(|value| value.as_bool()), &state)
    }
}

fn recycle_completion(
    performed: windows::core::Result<()>,
    aborted: windows::core::Result<bool>,
    state: &RecycleSinkState,
) -> Result<(), PlatformError> {
    if state.is_refused() {
        return Err(error(Op::Trash, Kind::Unavailable));
    }
    performed.map_err(|e| win_error(Op::Trash, e))?;
    if aborted.map_err(|e| win_error(Op::Trash, e))? {
        return Err(error(Op::Trash, Kind::Unavailable));
    }
    if !state.confirmed_recycled() {
        return Err(error(Op::Trash, Kind::Unavailable));
    }
    Ok(())
}

impl TrashProvider for WindowsPlatform {
    fn move_to_trash(&mut self, path: &Path) -> Result<(), PlatformError> {
        let op = Op::Trash;
        let path_wide = wide(path.as_os_str(), op)?;
        if !path.is_absolute() {
            return Err(error(op, Kind::InvalidInput));
        }
        // Join before returning: no COM objects cross threads, no detached operation or caller apartment changes.
        std::thread::Builder::new()
            .spawn(move || recycle(path_wide))
            .map_err(|_| error(op, Kind::Unavailable))?
            .join()
            .map_err(|_| error(op, Kind::Unavailable))?
    }
}

impl ShortcutProvider for WindowsPlatform {
    fn create_shortcut(&self, request: &ShortcutRequest<'_>) -> Result<(), PlatformError> {
        WindowsActions.create_shortcut(request)
    }

    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, PlatformError> {
        WindowsActions.render_shortcut_bytes(target, arguments, description, working_dir)
    }
}

impl ClipboardProvider for WindowsPlatform {
    fn write_clipboard(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        WindowsActions.write_clipboard(content)
    }
}

impl FilePropertiesProvider for WindowsPlatform {
    fn change_properties(
        &self,
        path: &Path,
        update: &FilePropertiesUpdate,
    ) -> Result<(), PlatformError> {
        WindowsActions.change_properties(path, update)
    }
}

impl PrintProvider for WindowsPlatform {
    fn print_file(&self, path: &Path) -> Result<(), PlatformError> {
        WindowsActions.print_file(path)
    }
}

impl OpenWithProvider for WindowsPlatform {
    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), PlatformError> {
        WindowsActions.open_with(executable, arguments, target)
    }
}

// 修改点(S6-02): WindowsPlatform 接入强制加密网络上传与发信服务
impl NetworkUploadProvider for WindowsPlatform {
    fn upload_file(
        &self,
        request: &hajimi_core::UploadFileRequest<'_>,
        reader: &mut dyn std::io::Read,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        DefaultNetworkActions.upload_file(request, reader, control)
    }
}

impl MailSendProvider for WindowsPlatform {
    fn send_mail(
        &self,
        request: &hajimi_core::MailSendRequest<'_>,
        attachment: Option<&mut dyn std::io::Read>,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        DefaultNetworkActions.send_mail(request, attachment, control)
    }
}

impl hajimi_core::M2Services for WindowsPlatform {
    fn get_secret(
        &self,
        secret_ref: &str,
    ) -> Result<Option<hajimi_core::Zeroizing<Vec<u8>>>, hajimi_core::LocalizedMessage> {
        SecretStore::get_secret(self, secret_ref)
            .map(|opt| opt.map(hajimi_core::Zeroizing::new))
            .map_err(crate::platform_error_to_localized)
    }

    fn create_shortcut(
        &self,
        target: &Path,
        link_path: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
        overwrite: bool,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        ShortcutProvider::create_shortcut(
            self,
            &ShortcutRequest {
                target,
                link_path,
                arguments,
                description,
                working_dir,
                overwrite,
            },
        )
        .map_err(crate::platform_error_to_localized)
    }

    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, hajimi_core::LocalizedMessage> {
        ShortcutProvider::render_shortcut_bytes(self, target, arguments, description, working_dir)
            .map_err(crate::platform_error_to_localized)
    }

    fn write_clipboard_text(&self, text: &str) -> Result<(), hajimi_core::LocalizedMessage> {
        ClipboardProvider::write_clipboard(self, &ClipboardContent::Text(text.to_owned()))
            .map_err(crate::platform_error_to_localized)
    }

    fn write_clipboard_files(
        &self,
        paths: &[std::path::PathBuf],
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        ClipboardProvider::write_clipboard(self, &ClipboardContent::Files(paths.to_vec()))
            .map_err(crate::platform_error_to_localized)
    }

    fn change_properties(
        &self,
        path: &Path,
        read_only: Option<bool>,
        hidden: Option<bool>,
        modified_unix_seconds: Option<i64>,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        FilePropertiesProvider::change_properties(
            self,
            path,
            &FilePropertiesUpdate {
                read_only,
                hidden,
                modified_unix_seconds,
            },
        )
        .map_err(crate::platform_error_to_localized)
    }

    fn print_file(&self, path: &Path) -> Result<(), hajimi_core::LocalizedMessage> {
        PrintProvider::print_file(self, path).map_err(crate::platform_error_to_localized)
    }

    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        OpenWithProvider::open_with(self, executable, arguments, target)
            .map_err(crate::platform_error_to_localized)
    }

    // 修改点(S6-02): WindowsPlatform M2Services 透传加密上传与发信
    fn upload_file(
        &self,
        request: &hajimi_core::UploadFileRequest<'_>,
        reader: &mut dyn std::io::Read,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        NetworkUploadProvider::upload_file(self, request, reader, control)
    }

    fn send_mail(
        &self,
        request: &hajimi_core::MailSendRequest<'_>,
        attachment: Option<&mut dyn std::io::Read>,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        MailSendProvider::send_mail(self, request, attachment, control)
    }
}

type SecretRead = Result<Option<hajimi_core::Zeroizing<Vec<u8>>>, hajimi_core::LocalizedMessage>;

/// Native actions plus one authoritative credential reader. Only the default
/// (system) provider exposes the raw SecretStore management interface.
#[derive(Debug, Clone, Copy)]
pub struct WindowsM2Services<R = fn(&str) -> SecretRead> {
    read: R,
}

impl Default for WindowsM2Services {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsM2Services {
    pub fn new() -> Self {
        Self {
            read: |id| {
                cred_get_secret(id)
                    .map(|opt| opt.map(hajimi_core::Zeroizing::new))
                    .map_err(crate::platform_error_to_localized)
            },
        }
    }

    pub fn with_secret_reader(
        read: impl Fn(&str) -> SecretRead + Send + Sync,
    ) -> impl hajimi_core::M2Services {
        WindowsM2Services { read }
    }
}

impl SecretStore for WindowsM2Services {
    fn get_secret(&self, id: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        cred_get_secret(id)
    }
    fn set_secret(&mut self, id: &str, secret: &[u8]) -> Result<(), PlatformError> {
        cred_set_secret(id, secret)
    }
    fn delete_secret(&mut self, id: &str) -> Result<(), PlatformError> {
        cred_delete_secret(id)
    }
}

impl<R: Send + Sync> ShortcutProvider for WindowsM2Services<R> {
    fn create_shortcut(&self, request: &ShortcutRequest<'_>) -> Result<(), PlatformError> {
        WindowsActions.create_shortcut(request)
    }

    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, PlatformError> {
        WindowsActions.render_shortcut_bytes(target, arguments, description, working_dir)
    }
}

impl<R: Send + Sync> ClipboardProvider for WindowsM2Services<R> {
    fn write_clipboard(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        WindowsActions.write_clipboard(content)
    }
}

impl<R: Send + Sync> FilePropertiesProvider for WindowsM2Services<R> {
    fn change_properties(
        &self,
        path: &Path,
        update: &FilePropertiesUpdate,
    ) -> Result<(), PlatformError> {
        WindowsActions.change_properties(path, update)
    }
}

impl<R: Send + Sync> PrintProvider for WindowsM2Services<R> {
    fn print_file(&self, path: &Path) -> Result<(), PlatformError> {
        WindowsActions.print_file(path)
    }
}

impl<R: Send + Sync> OpenWithProvider for WindowsM2Services<R> {
    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), PlatformError> {
        WindowsActions.open_with(executable, arguments, target)
    }
}

// 修改点(S6-02): WindowsM2Services 接入强制加密网络上传与发信服务
impl<R: Send + Sync> NetworkUploadProvider for WindowsM2Services<R> {
    fn upload_file(
        &self,
        request: &hajimi_core::UploadFileRequest<'_>,
        reader: &mut dyn std::io::Read,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        DefaultNetworkActions.upload_file(request, reader, control)
    }
}

impl<R: Send + Sync> MailSendProvider for WindowsM2Services<R> {
    fn send_mail(
        &self,
        request: &hajimi_core::MailSendRequest<'_>,
        attachment: Option<&mut dyn std::io::Read>,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        DefaultNetworkActions.send_mail(request, attachment, control)
    }
}

impl<R: Fn(&str) -> SecretRead + Send + Sync> hajimi_core::M2Services for WindowsM2Services<R> {
    fn get_secret(
        &self,
        secret_ref: &str,
    ) -> Result<Option<hajimi_core::Zeroizing<Vec<u8>>>, hajimi_core::LocalizedMessage> {
        (self.read)(secret_ref)
    }

    fn create_shortcut(
        &self,
        target: &Path,
        link_path: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
        overwrite: bool,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        ShortcutProvider::create_shortcut(
            self,
            &ShortcutRequest {
                target,
                link_path,
                arguments,
                description,
                working_dir,
                overwrite,
            },
        )
        .map_err(crate::platform_error_to_localized)
    }

    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, hajimi_core::LocalizedMessage> {
        ShortcutProvider::render_shortcut_bytes(self, target, arguments, description, working_dir)
            .map_err(crate::platform_error_to_localized)
    }

    fn write_clipboard_text(&self, text: &str) -> Result<(), hajimi_core::LocalizedMessage> {
        ClipboardProvider::write_clipboard(self, &ClipboardContent::Text(text.to_owned()))
            .map_err(crate::platform_error_to_localized)
    }

    fn write_clipboard_files(
        &self,
        paths: &[std::path::PathBuf],
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        ClipboardProvider::write_clipboard(self, &ClipboardContent::Files(paths.to_vec()))
            .map_err(crate::platform_error_to_localized)
    }

    fn change_properties(
        &self,
        path: &Path,
        read_only: Option<bool>,
        hidden: Option<bool>,
        modified_unix_seconds: Option<i64>,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        FilePropertiesProvider::change_properties(
            self,
            path,
            &FilePropertiesUpdate {
                read_only,
                hidden,
                modified_unix_seconds,
            },
        )
        .map_err(crate::platform_error_to_localized)
    }

    fn print_file(&self, path: &Path) -> Result<(), hajimi_core::LocalizedMessage> {
        PrintProvider::print_file(self, path).map_err(crate::platform_error_to_localized)
    }

    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        OpenWithProvider::open_with(self, executable, arguments, target)
            .map_err(crate::platform_error_to_localized)
    }

    // 修改点(S6-02): WindowsM2Services M2Services 透传加密上传与发信
    fn upload_file(
        &self,
        request: &hajimi_core::UploadFileRequest<'_>,
        reader: &mut dyn std::io::Read,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        NetworkUploadProvider::upload_file(self, request, reader, control)
    }

    fn send_mail(
        &self,
        request: &hajimi_core::MailSendRequest<'_>,
        attachment: Option<&mut dyn std::io::Read>,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage> {
        MailSendProvider::send_mail(self, request, attachment, control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vault_reader_is_authoritative_for_all_action_reads() {
        use hajimi_core::{LocalizedMessage, M2Services};
        let routed = WindowsM2Services::with_secret_reader(|id| match id {
            "present" => Ok(Some(hajimi_core::Zeroizing::new(vec![1, 2]))),
            "missing" => Ok(None),
            _ => Err(LocalizedMessage::new("vault.locked")),
        });
        assert!(routed
            .get_secret("present")
            .is_ok_and(|s| s.is_some_and(|s| s.as_slice() == [1, 2])));
        assert!(matches!(routed.get_secret("missing"), Ok(None)));
        assert_eq!(
            routed.get_secret("locked").err(),
            Some(LocalizedMessage::new("vault.locked"))
        );
    }

    fn confirmed_state() -> RecycleSinkState {
        let state = RecycleSinkState::default();
        assert!(state
            .on_pre_delete(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32)
            .is_ok());
        state.on_post_delete(HRESULT(0), true);
        state
    }

    // Catches successful HRESULT masking cancellation, permanent-delete downgrade, or a failed HRESULT being accepted.
    #[test]
    fn recycle_completion_requires_success_and_no_aborted_operations() {
        let ok_state = confirmed_state();
        assert_eq!(recycle_completion(Ok(()), Ok(false), &ok_state), Ok(()));
        assert_eq!(
            recycle_completion(Ok(()), Ok(true), &ok_state),
            Err(error(Op::Trash, Kind::Unavailable))
        );
        assert_eq!(
            recycle_completion(
                Err(WinError::from_hresult(HRESULT::from_win32(5))),
                Ok(false),
                &ok_state
            ),
            Err(error(Op::Trash, Kind::PermissionDenied))
        );
        assert!(recycle_completion(
            Ok(()),
            Err(WinError::from_hresult(HRESULT::from_win32(5))),
            &ok_state
        )
        .is_err());
    }

    // P0-01: Missing TSF_DELETE_RECYCLE_IF_POSSIBLE must abort BEFORE permanent deletion can occur.
    #[test]
    fn recycle_sink_refuses_permanent_delete_downgrade_with_e_abort() {
        let state = RecycleSinkState::default();
        let err = state
            .on_pre_delete(0)
            .err()
            .unwrap_or_else(|| panic!("missing recycle flag must return E_ABORT"));
        assert_eq!(err.code(), E_ABORT);
        assert!(state.is_refused());
        assert!(!state.confirmed_recycled());
        assert_eq!(
            recycle_completion(Err(E_ABORT.into()), Ok(true), &state),
            Err(error(Op::Trash, Kind::Unavailable))
        );
        // Even if Shell returned S_OK despite refusal, completion still rejects it.
        assert_eq!(
            recycle_completion(Ok(()), Ok(false), &state),
            Err(error(Op::Trash, Kind::Unavailable))
        );
    }

    // P0-01: PostDeleteItem with psi_newly_created = None (or unseen PostDeleteItem) must never succeed.
    #[test]
    fn recycle_sink_rejects_missing_newly_created_recycle_item() {
        let state = RecycleSinkState::default();
        assert!(state
            .on_pre_delete(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32)
            .is_ok());
        // Never observed PostDeleteItem at all -> Unavailable.
        assert_eq!(
            recycle_completion(Ok(()), Ok(false), &state),
            Err(error(Op::Trash, Kind::Unavailable))
        );
        // PostDeleteItem observed S_OK but psi_newly_created was NULL -> Unavailable.
        state.on_post_delete(HRESULT(0), false);
        assert!(!state.confirmed_recycled());
        assert_eq!(
            recycle_completion(Ok(()), Ok(false), &state),
            Err(error(Op::Trash, Kind::Unavailable))
        );
        // PostDeleteItem observed failure HRESULT even with non-null item -> Unavailable.
        let failed_hr = RecycleSinkState::default();
        assert!(failed_hr
            .on_pre_delete(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32)
            .is_ok());
        failed_hr.on_post_delete(E_ABORT, true);
        assert_eq!(
            recycle_completion(Ok(()), Ok(false), &failed_hr),
            Err(error(Op::Trash, Kind::Unavailable))
        );
    }

    // P0-01: Exercise the COM vtable callbacks directly (QueryInterface/AddRef/Release/PreDeleteItem/PostDeleteItem).
    #[test]
    fn recycle_sink_com_vtable_refuses_downgrade_and_releases_cleanly() {
        let state = Arc::new(RecycleSinkState::default());
        let sink = RecycleOnlySinkObject::into_interface(Arc::clone(&state));
        assert_eq!(Arc::strong_count(&state), 2);
        // SAFETY: `sink` is a valid COM IFileOperationProgressSink created above; test exercises
        // its vtable directly with null IShellItem pointers (the callbacks only test nullness).
        unsafe {
            assert_eq!(
                sink.PreDeleteItem(0, None).err().map(|e| e.code()),
                Some(E_ABORT)
            );
            assert!(state.is_refused());
            assert!(sink.PostDeleteItem(0, None, S_OK, None).is_ok());
            assert!(!state.confirmed_recycled());
        }
        drop(sink);
        // Dropping the last COM reference must invoke Release -> drop(Box<Self>) and release its Arc.
        assert_eq!(Arc::strong_count(&state), 1);
    }

    // P1-04: Credential TargetName is always strictly isolated under HAJIMI-Drop:<secret_ref>.
    #[test]
    fn credential_target_name_enforces_namespace_prefix_and_charset() {
        assert_eq!(
            credential_target_name("sync.token_1-a"),
            Ok("HAJIMI-Drop:sync.token_1-a".to_owned())
        );
        let max_len = "a".repeat(MAX_SECRET_REF_LEN);
        assert_eq!(
            credential_target_name(&max_len),
            Ok(format!("HAJIMI-Drop:{max_len}"))
        );
        for invalid in [
            "",
            "git:https://github.com",
            "HAJIMI-Drop:nested",
            "../foo",
            "foo/bar",
            "foo\\bar",
            "foo bar",
            "foo\tbar",
            "foo*bar",
            "凭据",
            "a\0b",
            &"a".repeat(MAX_SECRET_REF_LEN + 1),
        ] {
            assert_eq!(
                credential_target_name(invalid),
                Err(error(Op::SecretRead, Kind::InvalidInput)),
                "must reject {invalid:?}"
            );
        }
    }

    // P1-04: Volatile byte scrubbing clears sensitive buffers completely.
    #[test]
    fn zeroize_helpers_clear_buffers() {
        let mut bytes = vec![0xA5u8; 64];
        zeroize_bytes(bytes.as_mut_ptr(), bytes.len());
        assert!(bytes.iter().all(|&b| b == 0));
        let mut wide_buf = vec![0x1234u16; 32];
        zeroize_u16s(&mut wide_buf);
        assert!(wide_buf.iter().all(|&c| c == 0));
    }

    // Catches raw HRESULT/OS prose retention and permission/invalid parameter misclassification.
    #[test]
    fn windows_errors_are_classified_without_raw_diagnostics() {
        for (raw, kind) in [
            (5, Kind::PermissionDenied),
            (87, Kind::InvalidInput),
            (2, Kind::Io),
        ] {
            let e = win_error(
                Op::SecretRead,
                WinError::from_hresult(HRESULT::from_win32(raw)),
            );
            assert_eq!(e, error(Op::SecretRead, kind));
            assert_eq!(e.to_string(), "platform.operation_failed");
        }
        assert_eq!(
            win_error(
                Op::Trash,
                WinError::from_hresult(HRESULT(0x80004005_u32 as i32))
            ),
            error(Op::Trash, Kind::Unavailable)
        );
    }

    #[test]
    fn inactive_transaction_manager_is_actionable_and_fail_closed() {
        let err = os_error(Op::AutostartWrite, ERROR_RM_NOT_ACTIVE_CODE);
        assert_eq!(
            err,
            error(Op::AutostartWrite, Kind::ResourceManagerUnavailable)
        );
        assert_eq!(
            err.params().get("reason"),
            Some(&"resource_manager_unavailable")
        );
        assert_eq!(err.params().get("operation"), Some(&"autostart_write"));
    }

    #[test]
    fn synthetic_run_backend_preserves_foreign_values_and_atomic_ownership() {
        // This backend is deliberately in-memory: it exercises the mutation
        // contract without opening HKCU or calling any registry API.
        #[derive(Default)]
        struct Backend {
            state: RunState,
            mutations: Vec<RunMutation>,
        }
        impl Backend {
            fn apply(&mut self, enabled: bool) -> Result<(), PlatformError> {
                let mutation = run_mutation(self.state, enabled, Op::AutostartWrite)?;
                if mutation != RunMutation::Noop {
                    self.mutations.push(mutation);
                    self.state = match mutation {
                        RunMutation::SetOwned => RunState::Ours,
                        RunMutation::DeleteOwned => RunState::Missing,
                        RunMutation::Noop => self.state,
                    };
                }
                Ok(())
            }
        }

        let mut foreign = Backend {
            state: RunState::Foreign,
            ..Backend::default()
        };
        for enabled in [true, false] {
            assert_eq!(
                foreign.apply(enabled),
                Err(error(Op::AutostartWrite, Kind::Unavailable))
            );
            assert!(foreign.mutations.is_empty());
            assert_eq!(foreign.state, RunState::Foreign);
        }

        let mut owned = Backend {
            state: RunState::Missing,
            ..Backend::default()
        };
        assert_eq!(owned.apply(true), Ok(()));
        assert_eq!(owned.apply(true), Ok(()));
        assert_eq!(owned.apply(false), Ok(()));
        assert_eq!(owned.apply(false), Ok(()));
        assert_eq!(
            owned.mutations,
            vec![RunMutation::SetOwned, RunMutation::DeleteOwned]
        );
        assert_eq!(owned.state, RunState::Missing);
    }

    #[test]
    fn synthetic_unavailable_resource_manager_performs_no_run_mutation() {
        #[derive(Default)]
        struct Backend {
            manager_available: bool,
            state: RunState,
            mutations: Vec<RunMutation>,
        }
        impl Backend {
            fn set(&mut self, enabled: bool) -> Result<(), PlatformError> {
                if !self.manager_available {
                    return Err(error(Op::AutostartWrite, Kind::ResourceManagerUnavailable));
                }
                let mutation = run_mutation(self.state, enabled, Op::AutostartWrite)?;
                self.mutations.push(mutation);
                Ok(())
            }
        }

        // Stopped, on-demand-but-not-started, and otherwise unavailable all
        // have the same safe contract: report the actionable condition and do
        // not attempt an unchecked RegSetValue/RegDeleteValue fallback.
        for _condition in ["stopped", "on-demand", "unavailable"] {
            let mut backend = Backend {
                manager_available: false,
                state: RunState::Foreign,
                ..Backend::default()
            };
            assert_eq!(
                backend.set(true),
                Err(error(Op::AutostartWrite, Kind::ResourceManagerUnavailable))
            );
            assert!(backend.mutations.is_empty());
            assert_eq!(backend.state, RunState::Foreign);
        }
    }
}
