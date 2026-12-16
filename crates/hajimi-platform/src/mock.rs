//! Deterministic, instance-local test double. Never calls filesystem or OS services.

use crate::{
    AutostartProvider, FileLockProbe, PlatformError, PlatformErrorKind, PlatformOperation,
    SecretStore, SendToProvider, TrashProvider,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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
