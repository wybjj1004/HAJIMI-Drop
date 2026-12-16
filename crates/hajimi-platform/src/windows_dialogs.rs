//! Pure Win32 Common Item Dialog (`IFileOpenDialog`) helpers for picking folders and files.
//! Runs on a dedicated STA thread so caller threads and WebView message loops are never altered
//! or blocked across incompatible COM apartments.
#![allow(unsafe_code)] // FFI is confined to this OS module; every COM/memory owner has a Drop guard.

use crate::{PlatformError, PlatformErrorKind as Kind, PlatformOperation as Op};
use std::{
    ffi::{OsStr, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows::{
    core::{Error as WinError, HRESULT, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_INVALID_PARAMETER, HWND, WIN32_ERROR,
        },
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            Common::COMDLG_FILTERSPEC, FileOpenDialog, FileSaveDialog, IFileOpenDialog,
            IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, FOS_FILEMUSTEXIST,
            FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
            FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
        },
    },
};

/// Display label and semicolon-delimited wildcard pattern (e.g. `"*.bmp;*.png"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogFilter {
    pub name: String,
    pub spec: String,
}

impl DialogFilter {
    pub fn new(name: impl Into<String>, spec: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            spec: spec.into(),
        }
    }
}

struct DialogRequest {
    owner_hwnd: Option<isize>,
    initial_dir: Option<PathBuf>,
    title: Option<String>,
    filters: Vec<DialogFilter>,
    pick_folders: bool,
}

struct SaveDialogRequest {
    owner_hwnd: Option<isize>,
    initial_dir: Option<PathBuf>,
    title: Option<String>,
    default_file_name: Option<String>,
    default_extension: Option<String>,
    filters: Vec<DialogFilter>,
}

/// Show a native Windows folder picker (`IFileOpenDialog` + `FOS_PICKFOLDERS`).
/// Returns `Ok(None)` when the user cancels the dialog.
pub fn pick_folder(
    owner_hwnd: Option<isize>,
    initial_dir: Option<&Path>,
    title: Option<&str>,
) -> Result<Option<PathBuf>, PlatformError> {
    run_dialog(DialogRequest {
        owner_hwnd,
        initial_dir: resolve_initial_dir(initial_dir),
        title: title.filter(|s| !s.trim().is_empty()).map(str::to_owned),
        filters: Vec::new(),
        pick_folders: true,
    })
}

/// Show a native Windows file picker (`IFileOpenDialog`) with the given extension filters.
/// Returns `Ok(None)` when the user cancels the dialog.
pub fn pick_file(
    owner_hwnd: Option<isize>,
    initial_dir: Option<&Path>,
    title: Option<&str>,
    filters: &[DialogFilter],
) -> Result<Option<PathBuf>, PlatformError> {
    // Validate filters before spawning an OS thread.
    encode_filter_specs(filters)?;
    run_dialog(DialogRequest {
        owner_hwnd,
        initial_dir: resolve_initial_dir(initial_dir),
        title: title.filter(|s| !s.trim().is_empty()).map(str::to_owned),
        filters: filters.to_vec(),
        pick_folders: false,
    })
}

/// Show a native Windows save-file dialog (`IFileSaveDialog`) with optional default name/extension.
/// Returns `Ok(None)` when the user cancels the dialog.
pub fn pick_save_file(
    owner_hwnd: Option<isize>,
    initial_dir: Option<&Path>,
    title: Option<&str>,
    default_file_name: Option<&str>,
    default_extension: Option<&str>,
    filters: &[DialogFilter],
) -> Result<Option<PathBuf>, PlatformError> {
    encode_filter_specs(filters)?;
    let default_file_name = validate_optional_text(default_file_name)?;
    let default_extension = validate_optional_text(default_extension)?;
    let request = SaveDialogRequest {
        owner_hwnd,
        initial_dir: resolve_initial_dir(initial_dir),
        title: validate_optional_text(title)?,
        default_file_name,
        default_extension,
        filters: filters.to_vec(),
    };
    std::thread::Builder::new()
        .name("save-dialog".into())
        .spawn(move || show_save_dialog_sta(request))
        .map_err(|_| PlatformError::new(Op::FileDialog, Kind::Unavailable))?
        .join()
        .map_err(|_| PlatformError::new(Op::FileDialog, Kind::Unavailable))?
}

pub(crate) fn validate_optional_text(value: Option<&str>) -> Result<Option<String>, PlatformError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.contains('\0') {
        return Err(PlatformError::new(Op::FileDialog, Kind::InvalidInput));
    }
    Ok(Some(trimmed.to_owned()))
}

fn run_dialog(request: DialogRequest) -> Result<Option<PathBuf>, PlatformError> {
    // Join before returning: COM objects never cross threads and caller apartment stays untouched.
    std::thread::Builder::new()
        .name("file-dialog".into())
        .spawn(move || show_dialog_sta(request))
        .map_err(|_| PlatformError::new(Op::FileDialog, Kind::Unavailable))?
        .join()
        .map_err(|_| PlatformError::new(Op::FileDialog, Kind::Unavailable))?
}

struct Apartment;
impl Apartment {
    fn init() -> Result<Self, PlatformError> {
        // SAFETY: invoked only on a fresh dedicated OS thread with no prior COM apartment.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map(|()| Self)
            .map_err(win_error)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: paired 1:1 with a successful CoInitializeEx on this same thread, after COM drops.
        unsafe {
            CoUninitialize();
        }
    }
}

struct CoTaskMemStr(PWSTR);
impl Drop for CoTaskMemStr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: uniquely owns the allocator buffer returned by IShellItem::GetDisplayName.
            unsafe {
                CoTaskMemFree(Some(self.0 .0.cast()));
            }
        }
    }
}

fn show_dialog_sta(request: DialogRequest) -> Result<Option<PathBuf>, PlatformError> {
    let _apartment = Apartment::init()?;
    let encoded_filters = encode_filter_specs(&request.filters)?;
    let title_wide = match request.title.as_deref() {
        Some(title) => Some(wide_non_empty(OsStr::new(title))?),
        None => None,
    };
    let initial_wide = request
        .initial_dir
        .as_deref()
        .and_then(|dir| wide_non_empty(dir.as_os_str()).ok());

    // SAFETY: STA COM is active; all COM interfaces are dropped before `_apartment`.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(win_error)?;
        let mut options = dialog.GetOptions().map_err(win_error)?;
        options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
        if request.pick_folders {
            options |= FOS_PICKFOLDERS;
        } else {
            options |= FOS_FILEMUSTEXIST;
        }
        dialog.SetOptions(options).map_err(win_error)?;

        if let Some(title) = &title_wide {
            dialog.SetTitle(PCWSTR(title.as_ptr())).map_err(win_error)?;
        }

        if !request.pick_folders && !encoded_filters.is_empty() {
            let specs: Vec<COMDLG_FILTERSPEC> = encoded_filters
                .iter()
                .map(|(name, spec)| COMDLG_FILTERSPEC {
                    pszName: PCWSTR(name.as_ptr()),
                    pszSpec: PCWSTR(spec.as_ptr()),
                })
                .collect();
            dialog.SetFileTypes(&specs).map_err(win_error)?;
            dialog.SetFileTypeIndex(1).map_err(win_error)?;
        }

        if let Some(dir) = &initial_wide {
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
        }

        let owner = request
            .owner_hwnd
            .filter(|&hwnd| hwnd != 0)
            .map(|hwnd| HWND(hwnd as *mut _))
            .unwrap_or_default();

        match dialog.Show(owner) {
            Ok(()) => {}
            Err(err) if is_cancelled_hresult(err.code()) => return Ok(None),
            Err(err) => return Err(win_error(err)),
        }

        let item = dialog.GetResult().map_err(win_error)?;
        let display_name = CoTaskMemStr(item.GetDisplayName(SIGDN_FILESYSPATH).map_err(win_error)?);
        let wide = display_name.0.as_wide();
        Ok(Some(PathBuf::from(OsString::from_wide(wide))))
    }
}

fn show_save_dialog_sta(request: SaveDialogRequest) -> Result<Option<PathBuf>, PlatformError> {
    let _apartment = Apartment::init()?;
    let encoded_filters = encode_filter_specs(&request.filters)?;
    let title_wide = match request.title.as_deref() {
        Some(title) => Some(wide_non_empty(OsStr::new(title))?),
        None => None,
    };
    let default_name_wide = match request.default_file_name.as_deref() {
        Some(name) => Some(wide_non_empty(OsStr::new(name))?),
        None => None,
    };
    let default_ext_wide = match request.default_extension.as_deref() {
        Some(ext) => Some(wide_non_empty(OsStr::new(ext.trim_start_matches('.')))?),
        None => None,
    };
    let initial_wide = request
        .initial_dir
        .as_deref()
        .and_then(|dir| wide_non_empty(dir.as_os_str()).ok());

    // SAFETY: STA COM is active; all COM interfaces are dropped before `_apartment`.
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).map_err(win_error)?;
        let mut options = dialog.GetOptions().map_err(win_error)?;
        options |= FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR | FOS_OVERWRITEPROMPT;
        dialog.SetOptions(options).map_err(win_error)?;

        if let Some(title) = &title_wide {
            dialog.SetTitle(PCWSTR(title.as_ptr())).map_err(win_error)?;
        }
        if !encoded_filters.is_empty() {
            let specs: Vec<COMDLG_FILTERSPEC> = encoded_filters
                .iter()
                .map(|(name, spec)| COMDLG_FILTERSPEC {
                    pszName: PCWSTR(name.as_ptr()),
                    pszSpec: PCWSTR(spec.as_ptr()),
                })
                .collect();
            dialog.SetFileTypes(&specs).map_err(win_error)?;
            dialog.SetFileTypeIndex(1).map_err(win_error)?;
        }
        if let Some(ext) = &default_ext_wide {
            dialog
                .SetDefaultExtension(PCWSTR(ext.as_ptr()))
                .map_err(win_error)?;
        }
        if let Some(name) = &default_name_wide {
            dialog
                .SetFileName(PCWSTR(name.as_ptr()))
                .map_err(win_error)?;
        }
        if let Some(dir) = &initial_wide {
            if let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir.as_ptr()), None)
            {
                let _ = dialog.SetFolder(&folder);
            }
        }

        let owner = request
            .owner_hwnd
            .filter(|&hwnd| hwnd != 0)
            .map(|hwnd| HWND(hwnd as *mut _))
            .unwrap_or_default();

        match dialog.Show(owner) {
            Ok(()) => {}
            Err(err) if is_cancelled_hresult(err.code()) => return Ok(None),
            Err(err) => return Err(win_error(err)),
        }

        let item = dialog.GetResult().map_err(win_error)?;
        let display_name = CoTaskMemStr(item.GetDisplayName(SIGDN_FILESYSPATH).map_err(win_error)?);
        let wide = display_name.0.as_wide();
        Ok(Some(PathBuf::from(OsString::from_wide(wide))))
    }
}

/// Resolve an optional user-supplied initial path to the nearest existing absolute directory.
/// Non-existent, relative, or invalid inputs yield `None` so the OS falls back gracefully.
pub fn resolve_initial_dir(input: Option<&Path>) -> Option<PathBuf> {
    let path = input?;
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return None;
    }
    if path.is_dir() {
        return Some(path.to_path_buf());
    }
    let parent = path.parent()?;
    parent.is_dir().then(|| parent.to_path_buf())
}

/// NUL-terminated UTF-16 `(name, spec)` pair ready for `COMDLG_FILTERSPEC`.
pub type EncodedFilter = (Vec<u16>, Vec<u16>);

/// Encode dialog filters into NUL-terminated UTF-16 `(name, spec)` buffers, rejecting empty or
/// interior-NUL entries before crossing the COM boundary.
pub fn encode_filter_specs(filters: &[DialogFilter]) -> Result<Vec<EncodedFilter>, PlatformError> {
    let mut encoded = Vec::with_capacity(filters.len());
    for filter in filters {
        if filter.name.trim().is_empty() || filter.spec.trim().is_empty() {
            return Err(PlatformError::new(Op::FileDialog, Kind::InvalidInput));
        }
        encoded.push((
            wide_non_empty(OsStr::new(&filter.name))?,
            wide_non_empty(OsStr::new(&filter.spec))?,
        ));
    }
    Ok(encoded)
}

/// Returns `true` when `code` represents the standard Win32 `ERROR_CANCELLED` dialog dismissal.
pub fn is_cancelled_hresult(code: HRESULT) -> bool {
    code == HRESULT::from_win32(ERROR_CANCELLED.0)
}

fn wide_non_empty(value: &OsStr) -> Result<Vec<u16>, PlatformError> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(PlatformError::new(Op::FileDialog, Kind::InvalidInput));
    }
    wide.push(0);
    Ok(wide)
}

fn win_error(err: WinError) -> PlatformError {
    let code = err.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        let kind = match WIN32_ERROR(code & 0xffff) {
            ERROR_ACCESS_DENIED => Kind::PermissionDenied,
            ERROR_INVALID_PARAMETER => Kind::InvalidInput,
            _ => Kind::Io,
        };
        PlatformError::new(Op::FileDialog, kind)
    } else {
        PlatformError::new(Op::FileDialog, Kind::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn resolve_initial_dir_handles_directories_files_and_invalid_paths() -> std::io::Result<()> {
        let root = std::env::current_exe()?.with_file_name(format!(
            "s45-dialog-dir-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        let file = root.join("sample.bmp");
        fs::write(&file, b"BM")?;
        let missing_child = root.join("not-here.png");

        assert_eq!(resolve_initial_dir(None), None);
        assert_eq!(resolve_initial_dir(Some(Path::new(""))), None);
        assert_eq!(resolve_initial_dir(Some(Path::new("relative\\dir"))), None);
        assert_eq!(resolve_initial_dir(Some(&root)), Some(root.clone()));
        assert_eq!(resolve_initial_dir(Some(&file)), Some(root.clone()));
        assert_eq!(
            resolve_initial_dir(Some(&missing_child)),
            Some(root.clone())
        );
        assert_eq!(
            resolve_initial_dir(Some(&root.join("missing\\nested\\file.bmp"))),
            None
        );

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn encode_filter_specs_validates_and_terminates_utf16_pairs() {
        let filters = [
            DialogFilter::new("Supported images", "*.bmp;*.png;*.jpg;*.jpeg;*.ico"),
            DialogFilter::new("Windows BMP", "*.bmp"),
        ];
        let encoded = encode_filter_specs(&filters);
        assert!(encoded.is_ok());
        if let Ok(encoded) = encoded {
            assert_eq!(encoded.len(), 2);
            assert_eq!(encoded[0].0.last(), Some(&0));
            assert_eq!(encoded[0].1.last(), Some(&0));
            assert_eq!(
                OsString::from_wide(&encoded[0].1[..encoded[0].1.len() - 1]),
                OsStr::new("*.bmp;*.png;*.jpg;*.jpeg;*.ico")
            );
        }

        for invalid in [
            DialogFilter::new("", "*.bmp"),
            DialogFilter::new("   ", "*.bmp"),
            DialogFilter::new("Images", ""),
            DialogFilter::new("Bad\0Name", "*.bmp"),
            DialogFilter::new("Images", "*.bmp\0*.png"),
        ] {
            assert_eq!(
                encode_filter_specs(&[invalid]),
                Err(PlatformError::new(Op::FileDialog, Kind::InvalidInput))
            );
        }
    }

    #[test]
    fn cancelled_hresult_matches_only_error_cancelled() {
        assert!(is_cancelled_hresult(HRESULT::from_win32(ERROR_CANCELLED.0)));
        assert!(!is_cancelled_hresult(HRESULT(0)));
        assert!(!is_cancelled_hresult(HRESULT::from_win32(
            ERROR_ACCESS_DENIED.0
        )));
    }

    #[test]
    fn save_dialog_optional_text_trims_and_rejects_interior_nul() {
        assert_eq!(validate_optional_text(None), Ok(None));
        assert_eq!(validate_optional_text(Some("   ")), Ok(None));
        assert_eq!(
            validate_optional_text(Some("  hajimi-drop-backup.json  ")),
            Ok(Some("hajimi-drop-backup.json".to_owned()))
        );
        assert_eq!(
            validate_optional_text(Some("bad\0name.json")),
            Err(PlatformError::new(Op::FileDialog, Kind::InvalidInput))
        );
    }
}
