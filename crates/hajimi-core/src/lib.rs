//! Cross-platform core models, planning, and verified filesystem operation contracts.

pub mod archive;
// 修改点(S7-02): 新增轻量内存暂存篮模块
pub mod basket;
pub mod crypto;
// 修改点(S7-01): 新增精确去重扫描与安全回收站清理计划模块
pub mod dedup;
pub mod error;
pub mod executor;
pub mod fs_ops;
pub mod i18n;
pub mod ledger;
pub mod legacy_import;
pub mod legacy_template;
pub mod matcher;
pub mod model;
pub mod planner;
pub mod split_join;
pub mod summary_out;
pub mod template;
pub mod undo;
pub mod updater;
pub mod watcher;

pub use error::CoreError;
pub use executor::{is_high_risk_step, M2Services, MailSendRequest, UploadFileRequest};
// 修改点(S6-02): 根导出 FsOps 取消检查契约供 hajimi-platform 网络动作复用
pub use fs_ops::{Checkpoint, FsErrorKind, NoCancellation, OperationControl};
pub use i18n::LocalizedMessage;
pub use legacy_import::{import_legacy_dropit_ini, ImportWarning, LegacyImport};
pub use legacy_template::{convert_legacy_template, LegacyTemplateConversion};
pub use model::{
    is_blocked_network_ip, normalize_remote_path, parse_host_key_sha256, validate_email_address,
    validate_network_host, validate_secret_ref, ActionSpec, ArchiveFormat, AudioTagField,
    ClipboardMode, Comparison, Condition, ConflictPolicy, ContinueWith, DateField, FileAttribute,
    FilterMode, ListFormat, MonitorMode, OnError, PlaylistFormat, Profile, Rule, SmtpSecurity,
    TargetKind, UnknownAction, UnknownCondition, UploadProtocol, MAX_MAIL_ATTACHMENT_BYTES,
    MAX_MAIL_BODY_BYTES, MAX_MAIL_RECIPIENTS, MAX_MAIL_SUBJECT_BYTES, MAX_SECRET_REF_LEN,
    MAX_UPLOAD_BYTES, SCHEMA_VERSION,
};
pub use planner::{discover_targets_fixed_point, PlanOutput};
pub use template::{
    is_windows_reserved_name, Template, TemplateContext, TemplateExpansion, TemplateMode,
};
pub use zeroize::Zeroizing;
