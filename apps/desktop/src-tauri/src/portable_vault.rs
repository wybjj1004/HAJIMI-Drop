//! Opt-in storage only. The host owns routing, the enable marker and session lifetime.
//! The caller must scrub the borrowed password and any bytes returned by SecretStore.

mod format;
mod storage;
#[cfg(test)]
mod tests;

use format::Cipher;
use hajimi_core::{validate_secret_ref, Zeroizing};
use hajimi_platform::{PlatformError, PlatformErrorKind, PlatformOperation, SecretStore};
use std::{
    fmt, io,
    path::{Path, PathBuf},
};
use storage::Snapshot;

pub const VAULT_FILE: &str = "credentials.hjvault";
pub const MAX_PASSWORD_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultState {
    Missing,
    Locked,
    Unlocked,
}

/// No paths, identifiers, input bytes, or upstream diagnostics in public errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultError {
    Locked,
    AlreadyUnlocked,
    Missing,
    AlreadyExists,
    Changed,
    UnsafePath,
    InvalidPassword,
    InvalidReference,
    TooLarge,
    InvalidFormat,
    UnsupportedVersion,
    /// Both a wrong password and a failed authentication tag.
    Authentication,
    Crypto,
    Io,
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl std::error::Error for VaultError {}

impl From<io::Error> for VaultError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::AlreadyExists => Self::AlreadyExists,
            io::ErrorKind::NotFound => Self::Missing,
            io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported => Self::UnsafePath,
            io::ErrorKind::InvalidData => Self::Changed,
            _ => Self::Io,
        }
    }
}

impl VaultError {
    fn platform(self, operation: PlatformOperation) -> PlatformError {
        let kind = match self {
            Self::InvalidReference | Self::TooLarge => PlatformErrorKind::InvalidInput,
            Self::Io => PlatformErrorKind::Io,
            _ => PlatformErrorKind::Unavailable,
        };
        PlatformError::new(operation, kind)
    }
}

type Result<T> = std::result::Result<T, VaultError>;

struct Session {
    cipher: Cipher,
    snapshot: Snapshot,
}

impl Session {
    fn plaintext(&self, path: &Path, id: &str) -> Result<Zeroizing<Vec<u8>>> {
        validate_secret_ref(id).map_err(|_| VaultError::InvalidReference)?;
        self.snapshot.verify(path)?;
        self.cipher.decrypt(&self.snapshot.bytes)
    }
}

/// No master password or decrypted entries are retained between calls.
pub struct PortableVault {
    path: PathBuf,
    session: Option<Session>,
}

impl fmt::Debug for PortableVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortableVault")
            .field("unlocked", &self.session.is_some())
            .finish_non_exhaustive()
    }
}

impl PortableVault {
    /// Pass the trusted portable data root, not a user-selected file or a reference.
    pub fn new(root: &Path) -> Self {
        Self {
            path: root.join(VAULT_FILE),
            session: None,
        }
    }

    /// A locked file is not authenticated until unlock. Never infer opt-in from presence.
    pub fn state(&self) -> Result<VaultState> {
        if let Some(session) = &self.session {
            session.snapshot.verify(&self.path)?;
            Ok(VaultState::Unlocked)
        } else if storage::exists(&self.path)? {
            Ok(VaultState::Locked)
        } else {
            Ok(VaultState::Missing)
        }
    }

    fn check_password(&self, password: &[u8]) -> Result<()> {
        if self.session.is_some() {
            return Err(VaultError::AlreadyUnlocked);
        }
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
            return Err(VaultError::InvalidPassword);
        }
        Ok(())
    }

    pub fn create(&mut self, password: &[u8]) -> Result<()> {
        self.check_password(password)?;
        if storage::exists(&self.path)? {
            return Err(VaultError::AlreadyExists);
        }
        let cipher = Cipher::new(password)?;
        let snapshot = Snapshot::publish(&self.path, cipher.seal(&Default::default())?, None)?;
        self.session = Some(Session { cipher, snapshot });
        Ok(())
    }

    pub fn unlock(&mut self, password: &[u8]) -> Result<()> {
        self.check_password(password)?;
        let snapshot = Snapshot::read(&self.path)?;
        let cipher = Cipher::open(password, &snapshot.bytes)?;
        // KDF work can take long enough for the drive/file to change.
        snapshot.verify(&self.path)?;
        self.session = Some(Session { cipher, snapshot });
        Ok(())
    }

    pub fn lock(&mut self) {
        self.session = None;
    }

    pub fn get(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let session = self.session.as_ref().ok_or(VaultError::Locked)?;
        let plain = session.plaintext(&self.path, id)?;
        Ok(format::decode(&plain)?
            .get(id)
            .map(|value| Zeroizing::new(value.to_vec())))
    }

    pub fn set(&mut self, id: &str, value: &[u8]) -> Result<()> {
        self.update(id, Some(value))
    }

    pub fn delete(&mut self, id: &str) -> Result<()> {
        self.update(id, None)
    }

    fn update(&mut self, id: &str, value: Option<&[u8]>) -> Result<()> {
        let session = self.session.as_mut().ok_or(VaultError::Locked)?;
        let encrypted = {
            let plain = session.plaintext(&self.path, id)?;
            let mut entries = format::decode(&plain)?;
            if let Some(value) = value {
                entries.insert(id, value);
            } else if entries.remove(id).is_none() {
                return Ok(());
            }
            session.cipher.seal(&entries)?
        };
        session.snapshot = Snapshot::publish(&self.path, encrypted, Some(&session.snapshot))?;
        Ok(())
    }
}

impl SecretStore for PortableVault {
    fn get_secret(&self, id: &str) -> std::result::Result<Option<Vec<u8>>, PlatformError> {
        self.get(id)
            .map(|secret| secret.map(|mut bytes| std::mem::take(&mut *bytes)))
            .map_err(|e| e.platform(PlatformOperation::SecretRead))
    }

    fn set_secret(&mut self, id: &str, value: &[u8]) -> std::result::Result<(), PlatformError> {
        self.set(id, value)
            .map_err(|e| e.platform(PlatformOperation::SecretWrite))
    }

    fn delete_secret(&mut self, id: &str) -> std::result::Result<(), PlatformError> {
        self.delete(id)
            .map_err(|e| e.platform(PlatformOperation::SecretDelete))
    }
}
