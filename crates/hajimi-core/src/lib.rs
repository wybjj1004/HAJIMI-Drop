//! Pure cross-platform model and localized error contracts. No filesystem execution.

pub mod error;
pub mod i18n;
pub mod legacy_template;
pub mod matcher;
pub mod model;
pub mod template;

pub use error::CoreError;
pub use i18n::LocalizedMessage;
pub use legacy_template::{convert_legacy_template, LegacyTemplateConversion};
pub use model::{
    ActionSpec, ArchiveFormat, Comparison, Condition, ConflictPolicy, ContinueWith, DateField,
    FileAttribute, FilterMode, MonitorMode, OnError, Profile, Rule, TargetKind, UnknownAction,
    SCHEMA_VERSION,
};
pub use template::{Template, TemplateContext, TemplateExpansion, TemplateMode};
