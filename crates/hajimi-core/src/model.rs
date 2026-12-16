use crate::{CoreError, LocalizedMessage};
use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Map, Value};

pub const SCHEMA_VERSION: u32 = 1;

/// Version cannot be changed in memory; all deserializers validate it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Profile {
    schema_version: u32,
    pub id: String,
    pub name: String,
    pub rules: Vec<Rule>,
}

impl Profile {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            id: id.into(),
            name: name.into(),
            rules: Vec::new(),
        }
    }

    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    /// User-facing JSON boundary: do not expose raw serde errors to a UI or CLI.
    pub fn from_json(input: &str) -> Result<Self, CoreError> {
        let wire: ProfileWire = serde_json::from_str(input)?;
        wire.try_into()
    }

    pub fn to_json(&self) -> Result<String, CoreError> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}

fn check_schema_version(version: Option<&Value>) -> Result<(), CoreError> {
    let Some(version) = version else {
        return Err(LocalizedMessage::new("profile.schema_version_missing").into());
    };
    if version.as_u64() != Some(u64::from(SCHEMA_VERSION)) {
        let mut message = LocalizedMessage::new("profile.schema_version_unsupported");
        message
            .params
            .insert("expected".into(), json!(SCHEMA_VERSION));
        message.params.insert("actual".into(), version.clone());
        return Err(message.into());
    }
    Ok(())
}

// Distinguish absent version from explicit null without defaulting either to v1.
#[derive(Default)]
struct InputVersion(Option<Value>);

impl<'de> Deserialize<'de> for InputVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Value::deserialize(deserializer).map(|value| Self(Some(value)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileWire {
    #[serde(default)]
    schema_version: InputVersion,
    id: String,
    name: String,
    #[serde(default)]
    rules: Vec<Rule>,
}

impl TryFrom<ProfileWire> for Profile {
    type Error = CoreError;

    fn try_from(wire: ProfileWire) -> Result<Self, Self::Error> {
        check_schema_version(wire.schema_version.0.as_ref())?;
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            id: wire.id,
            name: wire.name,
            rules: wire.rules,
        })
    }
}

impl<'de> Deserialize<'de> for Profile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = ProfileWire::deserialize(deserializer)?;
        wire.try_into().map_err(D::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default)]
    pub target_kind: TargetKind,
    #[serde(default)]
    pub filter_mode: FilterMode,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    pub actions: Vec<ActionSpec>,
    #[serde(default)]
    pub continue_matching: bool,
}

fn enabled_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    #[default]
    File,
    Directory,
    Both,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterMode {
    #[default]
    All,
    Any,
    None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    Skip,
    #[default]
    RenameNew,
    Overwrite,
    TrashExisting,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinueWith {
    #[default]
    Original,
    Copy,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    #[default]
    Stop,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorMode {
    Auto,
    Review,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveFormat {
    Zip,
    SevenZip,
    TarGz,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateField {
    Created,
    Modified,
    Accessed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileAttribute {
    ReadOnly,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioTagField {
    Title,
    Artist,
    Album,
    Year,
    Genre,
    Track,
}

impl AudioTagField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Year => "year",
            Self::Genre => "genre",
            Self::Track => "track",
        }
    }

    pub const fn template_key(self) -> &'static str {
        match self {
            Self::Title => "id3:title",
            Self::Artist => "id3:artist",
            Self::Album => "id3:album",
            Self::Year => "id3:year",
            Self::Genre => "id3:genre",
            Self::Track => "id3:track",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardMode {
    #[default]
    Paths,
    Names,
    Files,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListFormat {
    #[default]
    Txt,
    Csv,
    Json,
    Markdown,
    Html,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaylistFormat {
    #[default]
    M3u8,
    Pls,
}

pub const MAX_SECRET_REF_LEN: usize = 128;

/// Validates a credential reference identifier (`1..=128` ASCII `[A-Za-z0-9._-]`).
/// Aligned with `hajimi-platform` credential namespace validation; never echoes the value.
pub fn validate_secret_ref(secret_ref: &str) -> Result<(), CoreError> {
    if secret_ref.is_empty()
        || secret_ref.len() > MAX_SECRET_REF_LEN
        || !secret_ref
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(LocalizedMessage::new("action.secret_ref_invalid").into());
    }
    Ok(())
}

/// Opaque, immutable payload can only be created by deserializing an unknown condition type.
#[derive(Debug, Clone, PartialEq)]
pub struct UnknownCondition {
    raw: Map<String, Value>,
    condition_type: String,
}

impl UnknownCondition {
    pub fn raw(&self) -> &Map<String, Value> {
        &self.raw
    }

    pub fn condition_type(&self) -> &str {
        &self.condition_type
    }
}

/// Data only; regex, date, hash, and metadata validation belongs to the matcher steps.
#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    NameGlob {
        pattern: String,
        case_sensitive: bool,
    },
    NameRegex {
        pattern: String,
        case_sensitive: bool,
    },
    Extension {
        values: Vec<String>,
        case_sensitive: bool,
    },
    PathGlob {
        pattern: String,
        case_sensitive: bool,
    },
    Size {
        comparison: Comparison,
        bytes: u64,
    },
    Date {
        field: DateField,
        comparison: Comparison,
        unix_seconds: i64,
    },
    Attribute {
        attribute: FileAttribute,
        value: bool,
    },
    HashSha256 {
        value: String,
    },
    TextContains {
        value: String,
        case_sensitive: bool,
    },
    Exif {
        tag: String,
        value: String,
    },
    AudioTag {
        tag: AudioTagField,
        value: String,
        case_sensitive: bool,
    },
    Unknown(UnknownCondition),
}

// Remote derive shares the public enum's shape without letting unknown payloads mask known errors.
#[derive(Serialize, Deserialize)]
#[serde(
    remote = "Condition",
    tag = "type",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum KnownCondition {
    NameGlob {
        pattern: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    NameRegex {
        pattern: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    Extension {
        values: Vec<String>,
        #[serde(default)]
        case_sensitive: bool,
    },
    PathGlob {
        pattern: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    Size {
        comparison: Comparison,
        bytes: u64,
    },
    Date {
        field: DateField,
        comparison: Comparison,
        unix_seconds: i64,
    },
    Attribute {
        attribute: FileAttribute,
        value: bool,
    },
    HashSha256 {
        value: String,
    },
    TextContains {
        value: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    Exif {
        tag: String,
        value: String,
    },
    AudioTag {
        tag: AudioTagField,
        value: String,
        #[serde(default)]
        case_sensitive: bool,
    },
    #[serde(skip)]
    Unknown(UnknownCondition),
}

impl Condition {
    /// Mandatory gate for enabled rule compilation/planning; unknown conditions fail closed.
    pub fn ensure_supported(&self) -> Result<(), CoreError> {
        if let Self::Unknown(unknown) = self {
            let mut message = LocalizedMessage::new("matcher.condition_unsupported");
            message
                .params
                .insert("condition_type".into(), json!(unknown.condition_type));
            return Err(message.into());
        }
        Ok(())
    }
}

impl Serialize for Condition {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unknown(unknown) => unknown.raw.serialize(serializer),
            _ => KnownCondition::serialize(self, serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = deserializer.deserialize_map(ObjectVisitor)?;
        let condition_type = raw.get("type").and_then(Value::as_str).ok_or_else(|| {
            D::Error::custom(CoreError::from(LocalizedMessage::new(
                "profile.json_invalid",
            )))
        })?;
        match condition_type {
            "name_glob" | "name_regex" | "extension" | "path_glob" | "size" | "date"
            | "attribute" | "hash_sha256" | "text_contains" | "exif" | "audio_tag" => {
                KnownCondition::deserialize(Value::Object(raw))
                    .map_err(|error| D::Error::custom(CoreError::from(error)))
            }
            _ => Ok(Self::Unknown(UnknownCondition {
                condition_type: condition_type.to_owned(),
                raw,
            })),
        }
    }
}

/// Opaque, immutable payload can only be created by deserializing an unknown type.
#[derive(Debug, Clone, PartialEq)]
pub struct UnknownAction {
    raw: Map<String, Value>,
    action_type: String,
}

impl UnknownAction {
    pub fn raw(&self) -> &Map<String, Value> {
        &self.raw
    }

    pub fn action_type(&self) -> &str {
        &self.action_type
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActionSpec {
    Move {
        destination: String,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Copy {
        destination: String,
        conflict_policy: ConflictPolicy,
        continue_with: ContinueWith,
        on_error: OnError,
    },
    Rename {
        template: String,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Delete {
        permanent: bool,
        on_error: OnError,
    },
    Ignore {
        on_error: OnError,
    },
    Compress {
        destination: String,
        format: ArchiveFormat,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Extract {
        destination: String,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Encrypt {
        destination: String,
        secret_ref: String,
        delete_source: bool,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Decrypt {
        destination: String,
        secret_ref: String,
        delete_source: bool,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Split {
        destination_dir: String,
        chunk_bytes: u64,
        delete_source: bool,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Join {
        destination: String,
        delete_parts: bool,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    CreateShortcut {
        destination: String,
        arguments: String,
        description: String,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    CopyToClipboard {
        mode: ClipboardMode,
        on_error: OnError,
    },
    ChangeProperties {
        read_only: Option<bool>,
        hidden: Option<bool>,
        modified_unix_seconds: Option<i64>,
        on_error: OnError,
    },
    Print {
        on_error: OnError,
    },
    OpenWith {
        executable: String,
        arguments: Vec<String>,
        on_error: OnError,
    },
    CreateList {
        destination: String,
        format: ListFormat,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    CreatePlaylist {
        destination: String,
        format: PlaylistFormat,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    CreateGallery {
        destination: String,
        title: String,
        conflict_policy: ConflictPolicy,
        on_error: OnError,
    },
    Unknown(UnknownAction),
}

// Remote derive shares the public enum's shape without letting unknown payloads mask known errors.
#[derive(Serialize, Deserialize)]
#[serde(
    remote = "ActionSpec",
    tag = "type",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum KnownAction {
    Move {
        destination: String,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Copy {
        destination: String,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        continue_with: ContinueWith,
        #[serde(default)]
        on_error: OnError,
    },
    Rename {
        template: String,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Delete {
        #[serde(default)]
        permanent: bool,
        #[serde(default)]
        on_error: OnError,
    },
    Ignore {
        #[serde(default)]
        on_error: OnError,
    },
    Compress {
        destination: String,
        format: ArchiveFormat,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Extract {
        destination: String,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Encrypt {
        destination: String,
        secret_ref: String,
        #[serde(default)]
        delete_source: bool,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Decrypt {
        destination: String,
        secret_ref: String,
        #[serde(default)]
        delete_source: bool,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Split {
        destination_dir: String,
        chunk_bytes: u64,
        #[serde(default)]
        delete_source: bool,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    Join {
        destination: String,
        #[serde(default)]
        delete_parts: bool,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    CreateShortcut {
        destination: String,
        #[serde(default)]
        arguments: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    CopyToClipboard {
        #[serde(default)]
        mode: ClipboardMode,
        #[serde(default)]
        on_error: OnError,
    },
    ChangeProperties {
        #[serde(default)]
        read_only: Option<bool>,
        #[serde(default)]
        hidden: Option<bool>,
        #[serde(default)]
        modified_unix_seconds: Option<i64>,
        #[serde(default)]
        on_error: OnError,
    },
    Print {
        #[serde(default)]
        on_error: OnError,
    },
    OpenWith {
        executable: String,
        #[serde(default)]
        arguments: Vec<String>,
        #[serde(default)]
        on_error: OnError,
    },
    CreateList {
        destination: String,
        #[serde(default)]
        format: ListFormat,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    CreatePlaylist {
        destination: String,
        #[serde(default)]
        format: PlaylistFormat,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    CreateGallery {
        destination: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        conflict_policy: ConflictPolicy,
        #[serde(default)]
        on_error: OnError,
    },
    #[serde(skip)]
    Unknown(UnknownAction),
}

impl ActionSpec {
    /// Mandatory gate for future planning/execution; unknown actions are not an Ignore fallback.
    pub fn ensure_supported(&self) -> Result<(), CoreError> {
        if let Self::Unknown(unknown) = self {
            let mut message = LocalizedMessage::new("action.unsupported");
            message
                .params
                .insert("action_type".into(), json!(unknown.action_type));
            return Err(message.into());
        }
        Ok(())
    }
}

impl Serialize for ActionSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unknown(unknown) => unknown.raw.serialize(serializer),
            _ => KnownAction::serialize(self, serializer),
        }
    }
}

struct ObjectVisitor;

impl<'de> serde::de::Visitor<'de> for ObjectVisitor {
    type Value = Map<String, Value>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("profile.json_invalid")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut access: A,
    ) -> Result<Self::Value, A::Error> {
        let mut raw = Map::new();
        while let Some((key, value)) = access.next_entry::<String, Value>()? {
            if raw.insert(key, value).is_some() {
                return Err(A::Error::custom("profile.json_invalid"));
            }
        }
        Ok(raw)
    }
}

impl<'de> Deserialize<'de> for ActionSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = deserializer.deserialize_map(ObjectVisitor)?;
        let action_type = raw.get("type").and_then(Value::as_str).ok_or_else(|| {
            D::Error::custom(CoreError::from(LocalizedMessage::new(
                "profile.json_invalid",
            )))
        })?;
        match action_type {
            "move" | "copy" | "rename" | "delete" | "ignore" | "compress" | "extract"
            | "encrypt" | "decrypt" | "split" | "join" | "create_shortcut"
            | "copy_to_clipboard" | "change_properties" | "print" | "open_with" | "create_list"
            | "create_playlist" | "create_gallery" => KnownAction::deserialize(Value::Object(raw))
                .map_err(|error| D::Error::custom(CoreError::from(error))),
            _ => Ok(Self::Unknown(UnknownAction {
                action_type: action_type.to_owned(),
                raw,
            })),
        }
    }
}
