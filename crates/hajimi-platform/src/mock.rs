//! Deterministic, instance-local test double. Never calls filesystem or OS services.

use crate::{
    AutostartProvider, ClipboardContent, ClipboardProvider, FileLockProbe, FilePropertiesProvider,
    FilePropertiesUpdate, OpenWithProvider, PlatformError, PlatformErrorKind, PlatformOperation,
    PrintProvider, SecretStore, SendToProvider, ShortcutProvider, ShortcutRequest, TrashProvider,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Recorded successful `ShortcutProvider::create_shortcut` invocation in `MockPlatform`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedShortcut {
    pub target: PathBuf,
    pub link_path: PathBuf,
    pub arguments: String,
    pub description: String,
    pub working_dir: Option<PathBuf>,
    pub overwrite: bool,
}

/// Recorded successful `FilePropertiesProvider::change_properties` invocation in `MockPlatform`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPropertyChange {
    pub path: PathBuf,
    pub update: FilePropertiesUpdate,
}

/// Recorded successful `OpenWithProvider::open_with` invocation in `MockPlatform`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedOpenWith {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub target: PathBuf,
}

#[derive(Default)]
struct MockActionState {
    shortcuts: Vec<RecordedShortcut>,
    clipboard: Vec<ClipboardContent>,
    property_changes: Vec<RecordedPropertyChange>,
    prints: Vec<PathBuf>,
    open_with: Vec<RecordedOpenWith>,
}

/// In-memory test support, not a production credential vault. Deliberately has no
/// Debug implementation, so assertion diagnostics cannot dump stored credentials.
/// Paths are compared exactly, without filesystem normalization or existence checks.
#[derive(Default)]
pub struct MockPlatform {
    secrets: BTreeMap<String, Vec<u8>>,
    autostart: bool,
    sendto: bool,
    trashed: Vec<PathBuf>,
    locked: BTreeSet<PathBuf>,
    failures: BTreeMap<PlatformOperation, PlatformErrorKind>,
    actions: Mutex<MockActionState>,
}

impl MockPlatform {
    /// A fault persists for this operation until cleared with None; errors never
    /// commit state changes. Other operations and instances remain unaffected.
    pub fn set_failure(&mut self, operation: PlatformOperation, kind: Option<PlatformErrorKind>) {
        if let Some(kind) = kind {
            self.failures.insert(operation, kind);
        } else {
            self.failures.remove(&operation);
        }
    }

    pub fn set_locked(&mut self, path: impl Into<PathBuf>, locked: bool) {
        let path = path.into();
        if locked {
            self.locked.insert(path);
        } else {
            self.locked.remove(&path);
        }
    }

    /// Successful simulated trash calls only, in call order (including repeats).
    pub fn trashed_paths(&self) -> &[PathBuf] {
        &self.trashed
    }

    pub fn recorded_shortcuts(&self) -> Vec<RecordedShortcut> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shortcuts
            .clone()
    }

    pub fn recorded_clipboard(&self) -> Vec<ClipboardContent> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clipboard
            .clone()
    }

    pub fn recorded_property_changes(&self) -> Vec<RecordedPropertyChange> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .property_changes
            .clone()
    }

    pub fn recorded_prints(&self) -> Vec<PathBuf> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prints
            .clone()
    }

    pub fn recorded_open_with(&self) -> Vec<RecordedOpenWith> {
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open_with
            .clone()
    }

    fn check(&self, operation: PlatformOperation, valid: bool) -> Result<(), PlatformError> {
        if !valid {
            return Err(PlatformError::new(
                operation,
                PlatformErrorKind::InvalidInput,
            ));
        }
        match self.failures.get(&operation) {
            Some(kind) => Err(PlatformError::new(operation, *kind)),
            None => Ok(()),
        }
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && !id.contains('\0')
}

fn valid_mock_path(path: &Path) -> bool {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        !raw.encode_wide().any(|unit| unit == 0)
    }
    #[cfg(not(windows))]
    {
        !raw.to_string_lossy().contains('\0')
    }
}

impl TrashProvider for MockPlatform {
    fn move_to_trash(&mut self, path: &Path) -> Result<(), PlatformError> {
        self.check(PlatformOperation::Trash, !path.as_os_str().is_empty())?;
        self.trashed.push(path.to_path_buf());
        Ok(())
    }
}

impl SecretStore for MockPlatform {
    fn get_secret(&self, id: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        self.check(PlatformOperation::SecretRead, valid_id(id))?;
        Ok(self.secrets.get(id).cloned())
    }

    fn set_secret(&mut self, id: &str, secret: &[u8]) -> Result<(), PlatformError> {
        self.check(PlatformOperation::SecretWrite, valid_id(id))?;
        self.secrets.insert(id.to_owned(), secret.to_vec());
        Ok(())
    }

    fn delete_secret(&mut self, id: &str) -> Result<(), PlatformError> {
        self.check(PlatformOperation::SecretDelete, valid_id(id))?;
        self.secrets.remove(id);
        Ok(())
    }
}

impl AutostartProvider for MockPlatform {
    fn autostart_enabled(&self) -> Result<bool, PlatformError> {
        self.check(PlatformOperation::AutostartRead, true)?;
        Ok(self.autostart)
    }

    fn set_autostart_enabled(&mut self, enabled: bool) -> Result<(), PlatformError> {
        self.check(PlatformOperation::AutostartWrite, true)?;
        self.autostart = enabled;
        Ok(())
    }
}

impl SendToProvider for MockPlatform {
    fn sendto_enabled(&self) -> Result<bool, PlatformError> {
        self.check(PlatformOperation::SendToRead, true)?;
        Ok(self.sendto)
    }

    fn set_sendto_enabled(&mut self, enabled: bool) -> Result<(), PlatformError> {
        self.check(PlatformOperation::SendToWrite, true)?;
        self.sendto = enabled;
        Ok(())
    }
}

impl FileLockProbe for MockPlatform {
    fn is_available(&self, path: &Path) -> Result<bool, PlatformError> {
        self.check(PlatformOperation::LockProbe, !path.as_os_str().is_empty())?;
        Ok(!self.locked.contains(path))
    }
}

impl ShortcutProvider for MockPlatform {
    fn create_shortcut(&self, request: &ShortcutRequest<'_>) -> Result<(), PlatformError> {
        let valid = valid_mock_path(request.target)
            && valid_mock_path(request.link_path)
            && !request.arguments.contains('\0')
            && !request.description.contains('\0')
            && !request.working_dir.is_some_and(|dir| !valid_mock_path(dir));
        self.check(PlatformOperation::ShortcutCreate, valid)?;
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shortcuts
            .push(RecordedShortcut {
                target: request.target.to_path_buf(),
                link_path: request.link_path.to_path_buf(),
                arguments: request.arguments.to_owned(),
                description: request.description.to_owned(),
                working_dir: request.working_dir.map(Path::to_path_buf),
                overwrite: request.overwrite,
            });
        Ok(())
    }
}

impl ClipboardProvider for MockPlatform {
    fn write_clipboard(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        let valid = match content {
            ClipboardContent::Text(text) => !text.contains('\0'),
            ClipboardContent::Files(paths) => {
                !paths.is_empty() && paths.iter().all(|path| valid_mock_path(path))
            }
        };
        self.check(PlatformOperation::ClipboardWrite, valid)?;
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clipboard
            .push(content.clone());
        Ok(())
    }
}

impl FilePropertiesProvider for MockPlatform {
    fn change_properties(
        &self,
        path: &Path,
        update: &FilePropertiesUpdate,
    ) -> Result<(), PlatformError> {
        let valid = valid_mock_path(path) && !update.is_empty();
        self.check(PlatformOperation::FileProperties, valid)?;
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .property_changes
            .push(RecordedPropertyChange {
                path: path.to_path_buf(),
                update: *update,
            });
        Ok(())
    }
}

impl PrintProvider for MockPlatform {
    fn print_file(&self, path: &Path) -> Result<(), PlatformError> {
        self.check(PlatformOperation::Print, valid_mock_path(path))?;
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .prints
            .push(path.to_path_buf());
        Ok(())
    }
}

impl OpenWithProvider for MockPlatform {
    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), PlatformError> {
        let valid = valid_mock_path(executable)
            && valid_mock_path(target)
            && arguments.iter().all(|arg| !arg.contains('\0'));
        self.check(PlatformOperation::OpenWith, valid)?;
        self.actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open_with
            .push(RecordedOpenWith {
                executable: executable.to_path_buf(),
                arguments: arguments.to_vec(),
                target: target.to_path_buf(),
            });
        Ok(())
    }
}

impl hajimi_core::M2Services for MockPlatform {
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

    fn write_clipboard_text(&self, text: &str) -> Result<(), hajimi_core::LocalizedMessage> {
        ClipboardProvider::write_clipboard(self, &ClipboardContent::Text(text.to_owned()))
            .map_err(crate::platform_error_to_localized)
    }

    fn write_clipboard_files(
        &self,
        paths: &[PathBuf],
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
}
