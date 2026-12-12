//! Current-user Windows services. No shell execution, elevation or permanent-delete fallback.
#![allow(unsafe_code)] // FFI is confined to this OS module; each block documents pointer/handle ownership.

use crate::{
    AutostartProvider, FileLockProbe, PlatformError, PlatformErrorKind as Kind,
    PlatformOperation as Op, SecretStore, TrashProvider,
};
use std::{
    ffi::OsStr,
    fs::OpenOptions,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
};
use windows::{
    core::{w, Error as WinError, HRESULT, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER,
            ERROR_LOCK_VIOLATION, ERROR_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_SUCCESS, HANDLE,
            WIN32_ERROR,
        },
        Security::Credentials::*,
        Storage::FileSystem::{CommitTransaction, CreateTransaction},
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                COINIT_APARTMENTTHREADED,
            },
            Registry::*,
        },
        UI::Shell::{
            FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName,
            FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FOF_NOCONFIRMATION, FOF_NOERRORUI,
            FOF_NO_CONNECTED_ELEMENTS, FOF_SILENT,
        },
    },
};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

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
        out.extend(std::iter::repeat(b'\\' as u16).take(if c == b'"' as u16 {
            slashes * 2 + 1
        } else {
            slashes
        }));
        out.push(c);
        slashes = 0;
    }
    out.extend(std::iter::repeat(b'\\' as u16).take(slashes * 2));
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

impl FileLockProbe for WindowsPlatform {
    fn is_available(&self, path: &Path) -> Result<bool, PlatformError> {
        wide(path.as_os_str(), Op::LockProbe)?;
        match OpenOptions::new().write(true).share_mode(0).open(path) {
            Ok(handle) => {
                drop(handle);
                Ok(true)
            }
            Err(e) => match e.raw_os_error().map(|c| WIN32_ERROR(c as u32)) {
                Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => Ok(false),
                _ => Err(os_error(
                    Op::LockProbe,
                    e.raw_os_error().unwrap_or(0) as u32,
                )),
            },
        }
    }
}

fn secret_id(id: &str, op: Op) -> Result<Vec<u16>, PlatformError> {
    let value = wide(OsStr::new(id), op)?;
    if value.len() - 1 > CRED_MAX_GENERIC_TARGET_NAME_LENGTH as usize {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(value)
}
struct Credential(*mut CREDENTIALW);
impl Drop for Credential {
    fn drop(&mut self) {
        // SAFETY: this is the single owning guard of a successful CredReadW allocation.
        unsafe {
            CredFree(self.0.cast());
        }
    }
}
impl SecretStore for WindowsPlatform {
    fn get_secret(&self, id: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        let op = Op::SecretRead;
        let id = secret_id(id, op)?;
        let mut ptr = std::ptr::null_mut();
        // SAFETY: terminated UTF-16 id and writable output pointer remain alive for the call.
        let result = unsafe { CredReadW(PCWSTR(id.as_ptr()), CRED_TYPE_GENERIC, 0, &mut ptr) };
        match result {
            Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(None),
            Err(e) => Err(win_error(op, e)),
            Ok(()) => {
                let allocation = Credential(ptr);
                // SAFETY: successful CredReadW returns an initialized CREDENTIALW and blob owned by allocation.
                let credential = unsafe { &*allocation.0 };
                let len = credential.CredentialBlobSize as usize;
                let value = if len == 0 {
                    Vec::new()
                } else {
                    // SAFETY: CredReadW's blob is readable for exactly CredentialBlobSize bytes until CredFree.
                    unsafe { std::slice::from_raw_parts(credential.CredentialBlob, len) }.to_vec()
                };
                Ok(Some(value))
            }
        }
    }
    fn set_secret(&mut self, id: &str, secret: &[u8]) -> Result<(), PlatformError> {
        let op = Op::SecretWrite;
        let mut id = secret_id(id, op)?;
        if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err(error(op, Kind::InvalidInput));
        }
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(id.as_mut_ptr()),
            CredentialBlobSize: secret.len() as u32,
            CredentialBlob: secret.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: CredWriteW only reads the initialized structure, terminated name and borrowed binary blob during this call.
        unsafe { CredWriteW(&credential, 0) }.map_err(|e| win_error(op, e))
    }
    fn delete_secret(&mut self, id: &str) -> Result<(), PlatformError> {
        let op = Op::SecretDelete;
        let id = secret_id(id, op)?;
        // SAFETY: terminated UTF-16 name is live; no credential contents are requested or logged.
        match unsafe { CredDeleteW(PCWSTR(id.as_ptr()), CRED_TYPE_GENERIC, 0) } {
            Ok(()) => Ok(()),
            Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => Ok(()),
            Err(e) => Err(win_error(op, e)),
        }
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
#[derive(PartialEq, Eq)]
enum RunState {
    Missing,
    Ours,
    Foreign,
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
        status(op, code)?;
        let key = Key(key);
        // A registry transaction makes ownership check + mutation atomic against competing writers.
        match (self.run_state(key.0, op)?, enabled) {
            (RunState::Foreign, _) => return Err(error(op, Kind::Unavailable)),
            (RunState::Missing, true) => {
                // SAFETY: live transacted handle and terminated name; command is an exact REG_SZ byte buffer.
                status(op, unsafe {
                    RegSetValueExW(
                        key.0,
                        PCWSTR(self.run_name.as_ptr()),
                        0,
                        REG_SZ,
                        Some(&self.command),
                    )
                })?;
            }
            (RunState::Ours, false) => {
                // SAFETY: ownership was checked within this same transaction; never deletes the Run key.
                status(op, unsafe {
                    RegDeleteValueW(key.0, PCWSTR(self.run_name.as_ptr()))
                })?;
            }
            _ => return Ok(()),
        }
        // SAFETY: tx uniquely owns the live transaction; failure is returned, never retried non-transactionally.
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
fn recycle(path: Vec<u16>) -> Result<(), PlatformError> {
    let op = Op::Trash;
    // SAFETY: called only on a fresh dedicated thread, with no previous COM apartment.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .map_err(|e| win_error(op, e))?;
    let _apartment = Apartment;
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
            .DeleteItem(&item, None)
            .map_err(|e| win_error(op, e))?;
        let performed = operation.PerformOperations();
        // Required even when PerformOperations fails: successful HRESULT alone does not mean completion.
        let aborted = operation.GetAnyOperationsAborted();
        recycle_completion(performed, aborted.map(|value| value.as_bool()))
    }
}

fn recycle_completion(
    performed: windows::core::Result<()>,
    aborted: windows::core::Result<bool>,
) -> Result<(), PlatformError> {
    performed.map_err(|e| win_error(Op::Trash, e))?;
    if aborted.map_err(|e| win_error(Op::Trash, e))? {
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

#[cfg(test)]
mod tests {
    use super::*;

    // Catches successful HRESULT masking cancellation, or a failed HRESULT being accepted.
    #[test]
    fn recycle_completion_requires_success_and_no_aborted_operations() {
        assert_eq!(recycle_completion(Ok(()), Ok(false)), Ok(()));
        assert_eq!(
            recycle_completion(Ok(()), Ok(true)),
            Err(error(Op::Trash, Kind::Unavailable))
        );
        assert_eq!(
            recycle_completion(
                Err(WinError::from_hresult(HRESULT::from_win32(5))),
                Ok(false)
            ),
            Err(error(Op::Trash, Kind::PermissionDenied))
        );
        assert!(
            recycle_completion(Ok(()), Err(WinError::from_hresult(HRESULT::from_win32(5))))
                .is_err()
        );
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
}
