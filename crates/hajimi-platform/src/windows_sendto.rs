//! Windows Explorer "SendTo" shortcut integration via COM `IShellLinkW` + `IPersistFile`.
//! Ownership is verified before overwriting or deleting so foreign `.lnk` files are never touched.
#![allow(unsafe_code)] // FFI is confined to this OS module; every COM/memory owner has a Drop guard.

use crate::{PlatformError, PlatformErrorKind as Kind, PlatformOperation as Op, SendToProvider};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
};
use windows::{
    core::{Error as WinError, Interface, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, RPC_E_CHANGED_MODE, WIN32_ERROR,
        },
        Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
        },
        UI::Shell::{
            FOLDERID_SendTo, IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DEFAULT,
            SLGP_RAWPATH,
        },
    },
};

pub const SENDTO_SHORTCUT_NAME: &str = "HAJIMI-Drop.lnk";
pub const SENDTO_ARGUMENT: &str = "--send-to";
const SENDTO_DESCRIPTION: &str = "HAJIMI-Drop";
const MAX_LINK_TEXT: usize = 32768;

/// Manages `HAJIMI-Drop.lnk` inside the user's Explorer SendTo folder (or an explicit directory in tests).
pub struct WindowsSendTo {
    shortcut_name: String,
    executable: PathBuf,
    arguments: String,
    sendto_dir: Option<PathBuf>,
}

impl WindowsSendTo {
    /// Bind to the current user's `%APPDATA%\Microsoft\Windows\SendTo` folder and absolute executable.
    pub fn new(executable: &Path) -> Result<Self, PlatformError> {
        validate_executable(executable, Op::SendToWrite)?;
        Ok(Self {
            shortcut_name: SENDTO_SHORTCUT_NAME.to_owned(),
            executable: executable.to_path_buf(),
            arguments: SENDTO_ARGUMENT.to_owned(),
            sendto_dir: None,
        })
    }

    /// Testable constructor targeting an explicit absolute directory instead of the real SendTo folder.
    pub fn in_dir(sendto_dir: PathBuf, executable: &Path) -> Result<Self, PlatformError> {
        validate_executable(executable, Op::SendToWrite)?;
        if !sendto_dir.is_absolute() {
            return Err(error(Op::SendToWrite, Kind::InvalidInput));
        }
        wide(sendto_dir.as_os_str(), Op::SendToWrite)?;
        Ok(Self {
            shortcut_name: SENDTO_SHORTCUT_NAME.to_owned(),
            executable: executable.to_path_buf(),
            arguments: SENDTO_ARGUMENT.to_owned(),
            sendto_dir: Some(sendto_dir),
        })
    }

    fn resolve_dir(&self, op: Op) -> Result<PathBuf, PlatformError> {
        if let Some(dir) = &self.sendto_dir {
            return Ok(dir.clone());
        }
        resolve_known_sendto_dir(op)
    }

    fn shortcut_path(&self, op: Op) -> Result<PathBuf, PlatformError> {
        Ok(self.resolve_dir(op)?.join(&self.shortcut_name))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShortcutState {
    Missing,
    Ours,
    Foreign,
}

struct StaGuard {
    uninit: bool,
}

impl StaGuard {
    fn init(op: Op) -> Result<Self, PlatformError> {
        // SAFETY: initializes STA on the current thread; RPC_E_CHANGED_MODE means COM is already
        // initialized on this thread in another apartment and must not be paired with CoUninitialize.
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
            // SAFETY: paired 1:1 with a successful CoInitializeEx on this same thread, after COM drops.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct CoTaskMemStr(PWSTR);
impl Drop for CoTaskMemStr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: uniquely owns the CoTaskMem buffer allocated by SHGetKnownFolderPath.
            unsafe {
                CoTaskMemFree(Some(self.0 .0.cast()));
            }
        }
    }
}

fn resolve_known_sendto_dir(op: Op) -> Result<PathBuf, PlatformError> {
    // SAFETY: FOLDERID_SendTo is a static KNOWNFOLDERID; returned PWSTR is freed by CoTaskMemStr.
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_SendTo, KF_FLAG_DEFAULT, None) }
        .map_err(|e| win_error(op, e))?;
    let guarded = CoTaskMemStr(raw);
    // SAFETY: SHGetKnownFolderPath guarantees a NUL-terminated UTF-16 string on success.
    let wide = unsafe { guarded.0.as_wide() };
    if wide.is_empty() {
        return Err(error(op, Kind::Unavailable));
    }
    Ok(PathBuf::from(OsString::from_wide(wide)))
}

fn validate_executable(executable: &Path, op: Op) -> Result<(), PlatformError> {
    if !executable.is_absolute() {
        return Err(error(op, Kind::InvalidInput));
    }
    let units = wide(executable.as_os_str(), op)?;
    if units.contains(&(b'"' as u16)) || units.len() < 3 || units[units.len() - 2] == b'\\' as u16 {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(())
}

fn run_on_sta_thread<T: Send + 'static>(
    op: Op,
    task: impl FnOnce() -> Result<T, PlatformError> + Send + 'static,
) -> Result<T, PlatformError> {
    // Dedicated STA thread keeps COM interfaces thread-confined and immune to caller MTA apartments.
    std::thread::Builder::new()
        .name("sendto-com".into())
        .spawn(move || {
            let _guard = StaGuard::init(op)?;
            task()
        })
        .map_err(|_| error(op, Kind::Unavailable))?
        .join()
        .map_err(|_| error(op, Kind::Unavailable))?
}

fn inspect_shortcut(
    lnk_path: &Path,
    expected_exe: &Path,
    expected_args: &str,
    op: Op,
) -> Result<ShortcutState, PlatformError> {
    let meta = match fs::symlink_metadata(lnk_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ShortcutState::Missing),
        Err(err) => return Err(io_error(op, err)),
    };
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Ok(ShortcutState::Foreign);
    }
    let lnk_wide = wide(lnk_path.as_os_str(), op)?;
    let expected_exe_norm = normalize_compare_path(expected_exe);
    let expected_args = expected_args.trim().to_owned();
    run_on_sta_thread(op, move || {
        // SAFETY: STA COM is initialized on this thread; COM objects drop before StaGuard.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| win_error(op, e))?;
            let persist: IPersistFile = link.cast().map_err(|e| win_error(op, e))?;
            if persist.Load(PCWSTR(lnk_wide.as_ptr()), STGM_READ).is_err() {
                // Unknown or non-shortcut file using this name: refuse to clobber it.
                return Ok(ShortcutState::Foreign);
            }
            let mut target_buf = vec![0u16; MAX_LINK_TEXT];
            if link
                .GetPath(&mut target_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
                .is_err()
            {
                return Ok(ShortcutState::Foreign);
            }
            let mut args_buf = vec![0u16; MAX_LINK_TEXT];
            if link.GetArguments(&mut args_buf).is_err() {
                return Ok(ShortcutState::Foreign);
            }
            let target = PathBuf::from(wide_to_os_string(&target_buf));
            let args = wide_to_os_string(&args_buf).to_string_lossy().into_owned();
            if normalize_compare_path(&target) == expected_exe_norm && args.trim() == expected_args
            {
                Ok(ShortcutState::Ours)
            } else {
                Ok(ShortcutState::Foreign)
            }
        }
    })
}

fn create_shortcut(
    lnk_path: &Path,
    executable: &Path,
    arguments: &str,
    op: Op,
) -> Result<(), PlatformError> {
    let parent = lnk_path
        .parent()
        .ok_or_else(|| error(op, Kind::InvalidInput))?;
    let parent_meta = fs::symlink_metadata(parent).map_err(|e| io_error(op, e))?;
    if !parent_meta.is_dir() || parent_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    {
        return Err(error(op, Kind::InvalidInput));
    }

    let lnk_wide = wide(lnk_path.as_os_str(), op)?;
    let exe_wide = wide(executable.as_os_str(), op)?;
    let args_wide = wide(OsStr::new(arguments), op)?;
    let desc_wide = wide(OsStr::new(SENDTO_DESCRIPTION), op)?;
    let work_dir_wide = executable
        .parent()
        .map(|p| wide(p.as_os_str(), op))
        .transpose()?;

    run_on_sta_thread(op, move || {
        // SAFETY: STA COM is active; all UTF-16 buffers are NUL-terminated and live through the calls.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| win_error(op, e))?;
            link.SetPath(PCWSTR(exe_wide.as_ptr()))
                .map_err(|e| win_error(op, e))?;
            link.SetArguments(PCWSTR(args_wide.as_ptr()))
                .map_err(|e| win_error(op, e))?;
            link.SetIconLocation(PCWSTR(exe_wide.as_ptr()), 0)
                .map_err(|e| win_error(op, e))?;
            link.SetDescription(PCWSTR(desc_wide.as_ptr()))
                .map_err(|e| win_error(op, e))?;
            if let Some(work_dir) = &work_dir_wide {
                link.SetWorkingDirectory(PCWSTR(work_dir.as_ptr()))
                    .map_err(|e| win_error(op, e))?;
            }
            let persist: IPersistFile = link.cast().map_err(|e| win_error(op, e))?;
            persist
                .Save(PCWSTR(lnk_wide.as_ptr()), true)
                .map_err(|e| win_error(op, e))?;
            Ok(())
        }
    })
}

impl SendToProvider for WindowsSendTo {
    fn sendto_enabled(&self) -> Result<bool, PlatformError> {
        let op = Op::SendToRead;
        let lnk_path = self.shortcut_path(op)?;
        Ok(
            inspect_shortcut(&lnk_path, &self.executable, &self.arguments, op)?
                == ShortcutState::Ours,
        )
    }

    fn set_sendto_enabled(&mut self, enabled: bool) -> Result<(), PlatformError> {
        let op = Op::SendToWrite;
        let lnk_path = self.shortcut_path(op)?;
        match (
            inspect_shortcut(&lnk_path, &self.executable, &self.arguments, op)?,
            enabled,
        ) {
            (ShortcutState::Foreign, _) => Err(error(op, Kind::Unavailable)),
            (ShortcutState::Ours, true) | (ShortcutState::Missing, false) => Ok(()),
            (ShortcutState::Missing, true) => {
                create_shortcut(&lnk_path, &self.executable, &self.arguments, op)
            }
            (ShortcutState::Ours, false) => match fs::remove_file(&lnk_path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(io_error(op, err)),
            },
        }
    }
}

fn wide(value: &OsStr, op: Op) -> Result<Vec<u16>, PlatformError> {
    let mut out: Vec<u16> = value.encode_wide().collect();
    if out.is_empty() || out.contains(&0) {
        return Err(error(op, Kind::InvalidInput));
    }
    out.push(0);
    Ok(out)
}

fn wide_to_os_string(buf: &[u16]) -> OsString {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
}

fn normalize_compare_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| raw.into_owned());
    stripped.replace('/', "\\").to_ascii_lowercase()
}

fn error(op: Op, kind: Kind) -> PlatformError {
    PlatformError::new(op, kind)
}

fn io_error(op: Op, err: io::Error) -> PlatformError {
    let kind = match err.kind() {
        io::ErrorKind::PermissionDenied => Kind::PermissionDenied,
        io::ErrorKind::InvalidInput => Kind::InvalidInput,
        _ => Kind::Io,
    };
    error(op, kind)
}

fn win_error(op: Op, err: WinError) -> PlatformError {
    let code = err.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        let kind = match WIN32_ERROR(code & 0xffff) {
            ERROR_ACCESS_DENIED => Kind::PermissionDenied,
            ERROR_INVALID_PARAMETER => Kind::InvalidInput,
            _ => Kind::Io,
        };
        error(op, kind)
    } else {
        error(op, Kind::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> io::Result<Self> {
            let root = std::env::current_exe()?.with_file_name(format!(
                "s45-sendto-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&root)?;
            Ok(Self(root))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn sendto_creates_verifies_and_removes_owned_shortcut_idempotently(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("roundtrip")?;
        let exe = std::env::current_exe()?;
        let mut provider = WindowsSendTo::in_dir(dir.0.clone(), &exe)?;

        assert_eq!(provider.sendto_enabled(), Ok(false));
        assert_eq!(provider.set_sendto_enabled(true), Ok(()));
        assert_eq!(provider.sendto_enabled(), Ok(true));
        assert!(dir.0.join(SENDTO_SHORTCUT_NAME).is_file());

        // Enabling again is idempotent.
        assert_eq!(provider.set_sendto_enabled(true), Ok(()));
        assert_eq!(provider.sendto_enabled(), Ok(true));

        // Disabling removes only our shortcut and is idempotent.
        assert_eq!(provider.set_sendto_enabled(false), Ok(()));
        assert_eq!(provider.sendto_enabled(), Ok(false));
        assert!(!dir.0.join(SENDTO_SHORTCUT_NAME).exists());
        assert_eq!(provider.set_sendto_enabled(false), Ok(()));
        Ok(())
    }

    #[test]
    fn sendto_refuses_to_clobber_or_delete_foreign_shortcuts_and_files(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("foreign")?;
        let exe_a = dir.0.join("app-a.exe");
        let exe_b = dir.0.join("app-b.exe");
        fs::write(&exe_a, b"a")?;
        fs::write(&exe_b, b"b")?;

        let mut owner_a = WindowsSendTo::in_dir(dir.0.clone(), &exe_a)?;
        let mut owner_b = WindowsSendTo::in_dir(dir.0.clone(), &exe_b)?;

        // Owner A creates its shortcut.
        assert_eq!(owner_a.set_sendto_enabled(true), Ok(()));
        assert_eq!(owner_a.sendto_enabled(), Ok(true));

        // Owner B sees it as foreign and refuses both enable and disable.
        assert_eq!(owner_b.sendto_enabled(), Ok(false));
        assert_eq!(
            owner_b.set_sendto_enabled(true),
            Err(error(Op::SendToWrite, Kind::Unavailable))
        );
        assert_eq!(
            owner_b.set_sendto_enabled(false),
            Err(error(Op::SendToWrite, Kind::Unavailable))
        );
        // Owner A's shortcut remains intact.
        assert_eq!(owner_a.sendto_enabled(), Ok(true));
        assert_eq!(owner_a.set_sendto_enabled(false), Ok(()));

        // Same exe with different arguments is also treated as foreign.
        let lnk = dir.0.join(SENDTO_SHORTCUT_NAME);
        create_shortcut(&lnk, &exe_a, "--other-flag", Op::SendToWrite)?;
        assert_eq!(owner_a.sendto_enabled(), Ok(false));
        assert_eq!(
            owner_a.set_sendto_enabled(false),
            Err(error(Op::SendToWrite, Kind::Unavailable))
        );
        fs::remove_file(&lnk)?;

        // Arbitrary non-shortcut file with the same name is also protected.
        fs::write(&lnk, b"foreign-content")?;
        assert_eq!(owner_a.sendto_enabled(), Ok(false));
        assert_eq!(
            owner_a.set_sendto_enabled(true),
            Err(error(Op::SendToWrite, Kind::Unavailable))
        );
        assert_eq!(
            owner_a.set_sendto_enabled(false),
            Err(error(Op::SendToWrite, Kind::Unavailable))
        );
        assert_eq!(fs::read(&lnk)?, b"foreign-content");
        Ok(())
    }

    #[test]
    fn sendto_rejects_relative_paths() {
        assert_eq!(
            WindowsSendTo::new(Path::new("relative.exe")).err(),
            Some(error(Op::SendToWrite, Kind::InvalidInput))
        );
        assert_eq!(
            WindowsSendTo::in_dir(PathBuf::from("relative"), Path::new(r"C:\app.exe")).err(),
            Some(error(Op::SendToWrite, Kind::InvalidInput))
        );
    }
}
