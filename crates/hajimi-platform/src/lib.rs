//! Platform contracts and adapters; filesystem adapters implement core authority ports.
//!
//! Adapters own their OS configuration (including the current application's autostart
//! command). Callers inject a provider, never select an OS implementation in core.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

pub mod mock;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod windows_dialogs;
#[cfg(windows)]
pub mod windows_fs;
#[cfg(windows)]
pub mod windows_image;
#[cfg(windows)]
pub mod windows_sendto;

/// Stable operation codes for localized diagnostics and fault injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlatformOperation {
    Trash,
    SecretRead,
    SecretWrite,
    SecretDelete,
    AutostartRead,
    AutostartWrite,
    LockProbe,
    FileDialog,
    ImageDecode,
    SendToRead,
    SendToWrite,
}

impl PlatformOperation {
    pub fn code(self) -> &'static str {
        match self {
            Self::Trash => "trash",
            Self::SecretRead => "secret_read",
            Self::SecretWrite => "secret_write",
            Self::SecretDelete => "secret_delete",
            Self::AutostartRead => "autostart_read",
            Self::AutostartWrite => "autostart_write",
            Self::LockProbe => "lock_probe",
            Self::FileDialog => "file_dialog",
            Self::ImageDecode => "image_decode",
            Self::SendToRead => "sendto_read",
            Self::SendToWrite => "sendto_write",
        }
    }
}

/// OS errors are classified without retaining raw diagnostics or credential data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformErrorKind {
    Unavailable,
    PermissionDenied,
    InvalidInput,
    Io,
}

impl PlatformErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::PermissionDenied => "permission_denied",
            Self::InvalidInput => "invalid_input",
            Self::Io => "io",
        }
    }
}

/// Structured diagnostic independent of core's message type, preventing a dependency cycle.
/// Consumers localize `key()` with `params()`; Display is only the stable key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformError {
    pub operation: PlatformOperation,
    pub kind: PlatformErrorKind,
}

impl PlatformError {
    pub fn new(operation: PlatformOperation, kind: PlatformErrorKind) -> Self {
        Self { operation, kind }
    }

    pub fn key(&self) -> &'static str {
        "platform.operation_failed"
    }

    pub fn params(&self) -> BTreeMap<&'static str, &'static str> {
        BTreeMap::from([
            ("operation", self.operation.code()),
            ("reason", self.kind.code()),
        ])
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.key())
    }
}

impl std::error::Error for PlatformError {}

/// A failed trash operation must never fall back to permanent deletion.
pub trait TrashProvider: Send + Sync {
    /// Move one file or directory to the OS trash; success means the OS accepted it.
    fn move_to_trash(&mut self, path: &Path) -> Result<(), PlatformError>;
}

/// Opaque credential references (nonempty, no NUL) and binary credential payloads.
/// Implementations must not log references or values. Missing reads return None;
/// deleting an absent reference succeeds. Empty payloads are valid credentials.
pub trait SecretStore: Send + Sync {
    fn get_secret(&self, id: &str) -> Result<Option<Vec<u8>>, PlatformError>;
    fn set_secret(&mut self, id: &str, secret: &[u8]) -> Result<(), PlatformError>;
    fn delete_secret(&mut self, id: &str) -> Result<(), PlatformError>;
}

/// Current-user autostart for the application configured by the adapter, not arbitrary commands.
pub trait AutostartProvider: Send + Sync {
    fn autostart_enabled(&self) -> Result<bool, PlatformError>;
    /// Idempotently enable or disable autostart without requiring administrator rights.
    fn set_autostart_enabled(&mut self, enabled: bool) -> Result<(), PlatformError>;
}

/// Current-user Windows Explorer SendTo shortcut integration.
pub trait SendToProvider: Send + Sync {
    fn sendto_enabled(&self) -> Result<bool, PlatformError>;
    /// Idempotently create or remove the application's owned SendTo shortcut.
    /// Must refuse to overwrite or delete foreign shortcuts with the same filename.
    fn set_sendto_enabled(&mut self, enabled: bool) -> Result<(), PlatformError>;
}

pub trait FileLockProbe: Send + Sync {
    /// True if an exclusive write handle can be acquired and immediately released;
    /// false for sharing/lock contention, Err for other probe failures (not found,
    /// permissions, etc.). This is a point-in-time probe, not a held lock or a
    /// guarantee against races; the executor must still handle operation failures.
    fn is_available(&self, path: &Path) -> Result<bool, PlatformError>;
}

/// Object-safe bundle for executor injection; individual providers remain usable separately.
pub trait PlatformServices:
    TrashProvider + SecretStore + AutostartProvider + FileLockProbe
{
}

impl<T: TrashProvider + SecretStore + AutostartProvider + FileLockProbe + ?Sized> PlatformServices
    for T
{
}

/// Returns `true` for UNC/network shares (`\\`, `//`, `\/`, `/\`), Win32/NT device paths
/// (`\\?\`, `\\.\`, `\??\`, `/??/`), empty paths, or paths containing NUL characters.
/// Reusable across image decoding, config/backup loading, and startup path checks to block
/// implicit SMB/WebDAV NTLM credential leaks and device-path bypasses.
pub fn is_unsafe_external_path(path: &Path) -> bool {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let units: Vec<u16> = raw.encode_wide().collect();
        if units.is_empty() || units.contains(&0) {
            return true;
        }
        let is_sep = |u: u16| u == u16::from(b'\\') || u == u16::from(b'/');
        // Reject UNC / extended-length / Win32 device prefixes (\\, //, \/, /\).
        if units.len() >= 2 && is_sep(units[0]) && is_sep(units[1]) {
            return true;
        }
        // Reject NT object namespace prefix (\??\ or /??/).
        if units.len() >= 4
            && is_sep(units[0])
            && units[1] == u16::from(b'?')
            && units[2] == u16::from(b'?')
            && is_sep(units[3])
        {
            return true;
        }
        false
    }
    #[cfg(not(windows))]
    {
        let s = raw.to_string_lossy();
        if s.contains('\0') {
            return true;
        }
        let b = s.as_bytes();
        let is_sep = |c: u8| c == b'\\' || c == b'/';
        (b.len() >= 2 && is_sep(b[0]) && is_sep(b[1]))
            || (b.len() >= 4 && is_sep(b[0]) && b[1] == b'?' && b[2] == b'?' && is_sep(b[3]))
    }
}
