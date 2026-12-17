//! Cross-platform core models, planning, and verified filesystem operation contracts.

pub mod archive;
pub mod crypto;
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
pub use executor::M2Services;
pub use i18n::LocalizedMessage;
pub use legacy_import::{import_legacy_dropit_ini, ImportWarning, LegacyImport};
pub use legacy_template::{convert_legacy_template, LegacyTemplateConversion};
pub use model::{
    validate_secret_ref, ActionSpec, ArchiveFormat, AudioTagField, ClipboardMode, Comparison,
    Condition, ConflictPolicy, ContinueWith, DateField, FileAttribute, FilterMode, ListFormat,
    MonitorMode, OnError, PlaylistFormat, Profile, Rule, TargetKind, UnknownAction,
    UnknownCondition, MAX_SECRET_REF_LEN, SCHEMA_VERSION,
};
pub use planner::{discover_targets_fixed_point, PlanOutput};
pub use template::{
    is_windows_reserved_name, Template, TemplateContext, TemplateExpansion, TemplateMode,
};
pub use zeroize::Zeroizing;
