//! Platform contracts and adapters; filesystem adapters implement core authority ports.
//!
//! Adapters own their OS configuration (including the current application's autostart
//! command). Callers inject a provider, never select an OS implementation in core.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub mod mock;
// 修改点(S6-02): 新增强制加密网络传输模块（SFTP / FTPS / SMTPS / STARTTLS）
pub mod network_actions;
#[cfg(windows)]
pub mod vault_paths;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod windows_actions;
#[cfg(windows)]
pub mod windows_dialogs;
#[cfg(windows)]
pub mod windows_fs;
#[cfg(windows)]
pub mod windows_http;
#[cfg(windows)]
pub mod windows_image;
#[cfg(windows)]
pub mod windows_sendto;

pub use hajimi_core::updater::{HttpsClient, UpdaterError, UpdaterErrorKind};
#[cfg(windows)]
pub use windows::WindowsM2Services;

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
    ShortcutCreate,
    ClipboardWrite,
    FileProperties,
    Print,
    OpenWith,
    // 修改点(S6-02): 新增远程加密上传与加密邮件发送操作码
    NetworkUpload,
    MailSend,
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
            Self::ShortcutCreate => "shortcut_create",
            Self::ClipboardWrite => "clipboard_write",
            Self::FileProperties => "file_properties",
            Self::Print => "print",
            Self::OpenWith => "open_with",
            Self::NetworkUpload => "network_upload",
            Self::MailSend => "mail_send",
        }
    }
}

/// OS errors are classified without retaining raw diagnostics or credential data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformErrorKind {
    Unavailable,
    /// The Windows Kernel Transaction Manager resource manager is not available
    /// (`ERROR_RM_NOT_ACTIVE`).
    ///
    /// 修改点(S5-R6): 对齐实际自启契约——在 Win32 `6801` 且 `KtmRm` 未启用时，
    /// `WindowsPlatform::set_autostart_enabled` 仅在 `RunKeyMutex` 命名互斥锁保护与同等
    /// 异源值拒绝检查下回退非事务注册表写入；其余调用方遇到此错误仍应提示用户修复。
    ResourceManagerUnavailable,
    PermissionDenied,
    InvalidInput,
    Io,
}

impl PlatformErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::ResourceManagerUnavailable => "resource_manager_unavailable",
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

/// Maps a [`PlatformError`] into a structured [`hajimi_core::LocalizedMessage`]
/// without leaking any raw OS strings, paths, or credential material.
pub fn platform_error_to_localized(err: PlatformError) -> hajimi_core::LocalizedMessage {
    let mut message = hajimi_core::LocalizedMessage::new(err.key());
    for (k, v) in err.params() {
        message.params.insert(k.to_owned(), v.into());
    }
    message
}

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

/// Parameters for creating a local Windows shortcut (`.lnk`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRequest<'a> {
    pub target: &'a Path,
    pub link_path: &'a Path,
    pub arguments: &'a str,
    pub description: &'a str,
    pub working_dir: Option<&'a Path>,
    pub overwrite: bool,
}

/// Creates local filesystem shortcuts while defending against reparse points and unapproved overwrites.
pub trait ShortcutProvider: Send + Sync {
    fn create_shortcut(&self, request: &ShortcutRequest<'_>) -> Result<(), PlatformError>;

    /// Serializes a local Windows `.lnk` payload in memory without touching the filesystem.
    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, PlatformError>;
}

/// Payload written to the OS clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    /// Unicode text (`CF_UNICODETEXT`).
    Text(String),
    /// Local file drop list (`CF_HDROP`).
    Files(Vec<PathBuf>),
}

/// Writes text or local file references to the OS clipboard.
pub trait ClipboardProvider: Send + Sync {
    fn write_clipboard(&self, content: &ClipboardContent) -> Result<(), PlatformError>;
}

/// Partial file attribute/timestamp update; at least one field must be `Some`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FilePropertiesUpdate {
    pub read_only: Option<bool>,
    pub hidden: Option<bool>,
    pub modified_unix_seconds: Option<i64>,
}

impl FilePropertiesUpdate {
    pub fn is_empty(&self) -> bool {
        self.read_only.is_none() && self.hidden.is_none() && self.modified_unix_seconds.is_none()
    }
}

/// Updates OS file attributes and/or modification timestamp without following reparse points.
pub trait FilePropertiesProvider: Send + Sync {
    fn change_properties(
        &self,
        path: &Path,
        update: &FilePropertiesUpdate,
    ) -> Result<(), PlatformError>;
}

/// Dispatches a non-executable local file to the OS default print handler.
pub trait PrintProvider: Send + Sync {
    fn print_file(&self, path: &Path) -> Result<(), PlatformError>;
}

/// Launches a controlled local `.exe` directly with explicit arguments and target path (no shell).
pub trait OpenWithProvider: Send + Sync {
    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), PlatformError>;
}

/// 修改点(S6-02): 强制加密远程文件上传端口（仅 SFTP / FTPS Explicit / FTPS Implicit）
pub trait NetworkUploadProvider: Send + Sync {
    fn upload_file(
        &self,
        request: &hajimi_core::UploadFileRequest<'_>,
        reader: &mut dyn std::io::Read,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage>;
}

/// 修改点(S6-02): 强制加密邮件发送端口（仅 SMTPS / STARTTLS）
pub trait MailSendProvider: Send + Sync {
    fn send_mail(
        &self,
        request: &hajimi_core::MailSendRequest<'_>,
        attachment: Option<&mut dyn std::io::Read>,
        control: &mut dyn hajimi_core::OperationControl,
    ) -> Result<(), hajimi_core::LocalizedMessage>;
}

/// Object-safe bundle for M2 system action providers; individual providers remain usable separately.
pub trait ActionPlatformServices:
    ShortcutProvider + ClipboardProvider + FilePropertiesProvider + PrintProvider + OpenWithProvider
{
}

impl<
        T: ShortcutProvider
            + ClipboardProvider
            + FilePropertiesProvider
            + PrintProvider
            + OpenWithProvider
            + ?Sized,
    > ActionPlatformServices for T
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
