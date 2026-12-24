//! Pure deterministic preview. A plan is not filesystem authority.
use crate::{
    matcher::{FileObservations, RuleMatch},
    validate_secret_ref, ActionSpec, AudioTagField, ConflictPolicy, CoreError, LocalizedMessage,
    Profile,
};
use chrono::NaiveDateTime;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SourceSnapshot {
    pub path: String,
    pub size: u64,
    pub mtime_nanos: i128,
    pub is_dir: bool,
}
/// Caller-supplied observations of the snapshot source, never of a virtual target.
/// Dates use UTC for created/modified; date and counter are explicit run inputs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanSource {
    pub snapshot: SourceSnapshot,
    pub created: Option<i64>,
    pub accessed: Option<i64>,
    pub read_only: Option<bool>,
    pub hidden: Option<bool>,
    pub content: FileObservations,
    pub date: Option<NaiveDateTime>,
    pub counter: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceEntry {
    pub path: String,
    pub is_dir: bool,
}
/// Complete relevant namespace observation, including occupied destination ancestors.
/// Absence means caller-observed absent, not that the planner checked the filesystem.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanInput {
    pub profile: Profile,
    pub sources: Vec<PlanSource>,
    pub existing: Vec<NamespaceEntry>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum StepStatus {
    Planned,
    Skipped,
    NotReached(LocalizedMessage),
    Rejected(LocalizedMessage),
}
/// RenameNew reserves the suffix path; Skip preserves the input. Overwrite is permanent
/// replacement; TrashExisting requires the executor to preserve the old target in trash
/// before committing. Neither policy may replace another planned output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub policy: ConflictPolicy,
    pub within_plan: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum PlanOutput {
    LocalFile(String),
    LocalMulti(Vec<String>),
    BatchAggregate(String),
    SideEffectOnly,
    RemoteTarget(String),
}

impl PlanOutput {
    /// Returns all concrete local filesystem output paths represented by this output.
    pub fn paths(&self) -> Vec<&str> {
        match self {
            Self::LocalFile(path) | Self::BatchAggregate(path) => vec![path.as_str()],
            Self::LocalMulti(paths) => paths.iter().map(String::as_str).collect(),
            Self::SideEffectOnly | Self::RemoteTarget(_) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanStep {
    pub rule_index: usize,
    pub action_index: usize,
    pub action: ActionSpec,
    pub from: String,
    pub to: Option<String>,
    pub output: PlanOutput,
    pub status: StepStatus,
    pub conflict: Option<Conflict>,
    pub warnings: Vec<LocalizedMessage>,
}

impl PlanStep {
    /// Returns every local target path touched by this step (`output` paths plus `to`, e.g., trash quarantine).
    pub fn target_paths(&self) -> Vec<&str> {
        let mut paths = self.output.paths();
        if let Some(to) = self.to.as_deref() {
            if !paths.contains(&to) {
                paths.push(to);
            }
        }
        paths
    }
}
/// Selection/approval is atomic at chain level, never independently per step.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanChain {
    pub source: SourceSnapshot,
    pub matches: Vec<RuleMatch>,
    pub steps: Vec<PlanStep>,
    pub risks: Vec<LocalizedMessage>,
    pub default_selected: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionPlan {
    pub chains: Vec<PlanChain>,
    pub requires_revalidation: bool,
    pub(crate) frozen: Option<Box<VerifiedPlan>>,
}
impl ExecutionPlan {
    /// Additional filesystem paths consumed by verified multi-input steps (e.g. `Join` sibling
    /// part files and `.hajimi.parts.json` manifests) beyond `chain.source` and `step.target_paths()`.
    pub fn extra_consumed_paths(&self) -> Vec<&str> {
        let Some(frozen) = self.frozen.as_deref() else {
            return Vec::new();
        };
        frozen
            .join_inputs
            .values()
            .flat_map(|inputs| inputs.keys().map(String::as_str))
            .collect()
    }

    /// Every source path and verified extra consumed input path referenced by this plan.
    pub fn consumed_paths(&self) -> Vec<&str> {
        let mut paths: Vec<&str> = self.chains.iter().map(|c| c.source.path.as_str()).collect();
        paths.extend(self.extra_consumed_paths());
        paths
    }
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VerifiedPlan {
    pub profile_id: String,
    pub chains: Vec<PlanChain>,
    pub rule_ids: Vec<String>,
    pub sources: Vec<crate::fs_ops::Manifest>,
    pub source_audio_tags: Vec<std::collections::BTreeMap<AudioTagField, String>>,
    pub targets: Vec<Vec<std::collections::BTreeMap<String, Option<crate::fs_ops::Manifest>>>>,
    pub ancestors: Vec<Vec<(std::path::PathBuf, Vec<u8>)>>,
    /// Frozen per-step discovered `Join` inputs (all part files + optional manifest) keyed by
    /// `(chain_index, step_index)` -> normalized path -> verified `Manifest`.
    pub join_inputs: std::collections::BTreeMap<
        (usize, usize),
        std::collections::BTreeMap<String, crate::fs_ops::Manifest>,
    >,
}
/// Keep the same reservation order during fixed-point discovery and sealing. Explicit
/// RunPaths gives the first submitted input priority; previews retain lexical order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceOrder {
    Lexical,
    Submitted,
}

pub struct Planner;
impl Planner {
    /// Shared preflight for profile editors and CLI checks, without candidate IO.
    pub fn validate_profile(profile: &Profile) -> Result<(), CoreError> {
        use crate::{Template, TemplateContext, TemplateMode};
        use std::path::Path;
        // The planner validates enabled conditions, action support and profile-wide limits
        // even without a candidate. Disabled imports stay inert until explicitly enabled.
        let input = PlanInput {
            profile: profile.clone(),
            sources: vec![],
            existing: vec![],
        };
        Self::build_plan(&input)?;
        let sample_id3 = std::collections::BTreeMap::from([
            (AudioTagField::Title, "Title".to_owned()),
            (AudioTagField::Artist, "Artist".to_owned()),
            (AudioTagField::Album, "Album".to_owned()),
            (AudioTagField::Year, "2026".to_owned()),
            (AudioTagField::Genre, "Rock".to_owned()),
            (AudioTagField::Track, "01".to_owned()),
        ]);
        let sample_exif = std::collections::BTreeMap::from([
            ("Make".to_owned(), "Camera".to_owned()),
            ("Model".to_owned(), "ModelX".to_owned()),
            ("DateTimeOriginal".to_owned(), "2026-01-01".to_owned()),
        ]);
        for rule in input.profile.rules.iter().filter(|r| r.enabled) {
            for action in &rule.actions {
                if let ActionSpec::Encrypt { secret_ref, .. }
                | ActionSpec::Decrypt { secret_ref, .. }
                | ActionSpec::Upload { secret_ref, .. }
                | ActionSpec::SendMail { secret_ref, .. } = action
                {
                    validate_secret_ref(secret_ref)?;
                }
                match action {
                    ActionSpec::Split { chunk_bytes, .. } => {
                        if *chunk_bytes < crate::split_join::MIN_CHUNK_BYTES {
                            return Err(problem("invalid_chunk_size").into());
                        }
                    }
                    ActionSpec::ChangeProperties {
                        read_only,
                        hidden,
                        modified_unix_seconds,
                        ..
                    } => {
                        validate_change_properties(*read_only, *hidden, *modified_unix_seconds)?;
                    }
                    ActionSpec::OpenWith {
                        executable,
                        arguments,
                        ..
                    } => {
                        validate_open_with(executable, arguments)?;
                    }
                    ActionSpec::CreateShortcut {
                        arguments,
                        description,
                        ..
                    } => {
                        validate_shortcut_params(arguments, description)?;
                    }
                    // 修改点(S6-01 + Phase B1): 静态预检 Upload / SendMail 全部强制加密与安全字段（含可选 FTPS 证书指纹）
                    ActionSpec::Upload {
                        protocol,
                        host,
                        port,
                        username,
                        remote_path,
                        host_key_sha256,
                        tls_cert_sha256,
                        ..
                    } => {
                        let sample = TemplateContext {
                            filename: "sample.txt",
                            parent: Some("folder"),
                            date: Some(Default::default()),
                            created: Some(Default::default()),
                            modified: Some(Default::default()),
                            counter: Some(1),
                            hash: Some("abcdef"),
                            id3: Some(&sample_id3),
                            exif: Some(&sample_exif),
                        };
                        validate_upload_spec(
                            *protocol,
                            host,
                            *port,
                            username,
                            remote_path,
                            host_key_sha256.as_deref(),
                            tls_cert_sha256.as_deref(),
                            &sample,
                        )?;
                    }
                    ActionSpec::SendMail {
                        host,
                        port,
                        username,
                        from,
                        to,
                        subject,
                        body,
                        ..
                    } => {
                        let sample = TemplateContext {
                            filename: "sample.txt",
                            parent: Some("folder"),
                            date: Some(Default::default()),
                            created: Some(Default::default()),
                            modified: Some(Default::default()),
                            counter: Some(1),
                            hash: Some("abcdef"),
                            id3: Some(&sample_id3),
                            exif: Some(&sample_exif),
                        };
                        validate_send_mail_spec(
                            host, *port, username, from, to, subject, body, &sample,
                        )?;
                    }
                    _ => {}
                }
                let (text, mode) = match action {
                    ActionSpec::Rename { template, .. } => (template, TemplateMode::Rename),
                    ActionSpec::Move { destination, .. }
                    | ActionSpec::Copy { destination, .. }
                    | ActionSpec::Compress { destination, .. }
                    | ActionSpec::Extract { destination, .. }
                    | ActionSpec::Encrypt { destination, .. }
                    | ActionSpec::Decrypt { destination, .. }
                    | ActionSpec::Join { destination, .. }
                    | ActionSpec::CreateShortcut { destination, .. }
                    | ActionSpec::CreateList { destination, .. }
                    | ActionSpec::CreatePlaylist { destination, .. }
                    | ActionSpec::CreateGallery { destination, .. } => {
                        (destination, TemplateMode::Destination)
                    }
                    ActionSpec::Split {
                        destination_dir, ..
                    } => (destination_dir, TemplateMode::Destination),
                    _ => continue,
                };
                // Validate static path structure even for rules that no input will match.
                let sample = TemplateContext {
                    filename: "sample.txt",
                    parent: Some("folder"),
                    date: Some(Default::default()),
                    created: Some(Default::default()),
                    modified: Some(Default::default()),
                    counter: Some(1),
                    hash: Some("abcdef"),
                    id3: Some(&sample_id3),
                    exif: Some(&sample_exif),
                };
                let path = Template::parse(text)?.expand(&sample, mode)?.value;
                if mode == TemplateMode::Destination
                    && (!Path::new(&path).is_absolute()
                        || path.replace('\\', "/").contains("//")
                        || path.ends_with(['/', '\\']))
                {
                    let mut message = LocalizedMessage::new("template.path_invalid");
                    message
                        .params
                        .insert("reason".into(), "absolute_leaf_required".into());
                    return Err(message.into());
                }
                if matches!(action, ActionSpec::CreateShortcut { .. }) && !has_lnk_extension(&path)
                {
                    return Err(problem("invalid_shortcut_extension").into());
                }
            }
        }
        Ok(())
    }

    /// Discover destination leaves using the same directory/extraction semantics as
    /// build_verified. This intermediate plan has no seal and cannot authorize execution.
    pub fn discover_targets(input: &PlanInput) -> Result<ExecutionPlan, CoreError> {
        Self::build(input, true, SourceOrder::Lexical)
    }

    /// Iteratively discover occupied destination leaves (including `RenameNew` suffixes
    /// and multi-step chains) until a fixed point is reached.
    pub fn discover_targets_fixed_point(
        input: &mut PlanInput,
        platform: &dyn crate::fs_ops::FsPlatform,
    ) -> Result<ExecutionPlan, CoreError> {
        discover_targets_fixed_point(input, platform)
    }

    /// Capture native content/identity and freeze rule IDs plus the entire preview.
    /// Mutable display fields are not execution authority; Executor compares them to this seal.
    pub fn build_verified(
        input: &PlanInput,
        platform: &dyn crate::fs_ops::FsPlatform,
    ) -> Result<ExecutionPlan, CoreError> {
        Self::build_verified_in_order(input, platform, SourceOrder::Lexical)
    }

    pub fn build_verified_in_order(
        input: &PlanInput,
        platform: &dyn crate::fs_ops::FsPlatform,
        order: SourceOrder,
    ) -> Result<ExecutionPlan, CoreError> {
        use crate::fs_ops::{manifest, NodeKind};
        use std::path::Path;
        let mut plan = Self::build(input, true, order)?;
        let source_sha256: std::collections::BTreeMap<String, &str> = input
            .sources
            .iter()
            .filter_map(|s| {
                s.content
                    .sha256
                    .as_deref()
                    .map(|hash| (identity(&s.snapshot.path), hash))
            })
            .collect();
        let source_audio_tags_map: std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<AudioTagField, String>,
        > = input
            .sources
            .iter()
            .map(|s| (identity(&s.snapshot.path), s.content.audio_tags.clone()))
            .collect();
        let existing_map: std::collections::BTreeMap<String, bool> = input
            .existing
            .iter()
            .map(|entry| (identity(&entry.path), entry.is_dir))
            .collect();
        let chain_source_keys: Vec<String> = plan
            .chains
            .iter()
            .map(|c| identity(&c.source.path))
            .collect();
        let all_planned_target_keys: Vec<String> = plan
            .chains
            .iter()
            .flat_map(|c| c.steps.iter())
            .filter(|s| matches!(s.status, StepStatus::Planned))
            .flat_map(PlanStep::target_paths)
            .map(identity)
            .collect();
        let mut sources = Vec::new();
        let mut source_audio_tags = Vec::new();
        let mut targets = Vec::new();
        let mut ancestors = Vec::new();
        let mut join_inputs: std::collections::BTreeMap<
            (usize, usize),
            std::collections::BTreeMap<String, crate::fs_ops::Manifest>,
        > = std::collections::BTreeMap::new();
        // Track (key, delete_parts, chain_index, step_index) across all verified Join steps.
        let mut seen_join_keys: Vec<(String, bool, usize, usize)> = Vec::new();
        for (chain_index, chain) in plan.chains.iter().enumerate() {
            let source = manifest(platform, Path::new(&chain.source.path))
                .map_err(|_| CoreError::from(problem("source_authority")))?;
            let root = &source.entries[Path::new("")].metadata;
            let nanos = root
                .modified
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| CoreError::from(problem("mtime_range")))?
                .as_nanos() as i128;
            if root.size != chain.source.size
                || nanos != chain.source.mtime_nanos
                || (root.kind == NodeKind::Directory) != chain.source.is_dir
            {
                return Err(problem("source_snapshot_changed").into());
            }
            if let Some(expected_hex) = source_sha256.get(&identity(&chain.source.path)) {
                let actual_matches =
                    source.entries[Path::new("")]
                        .sha256
                        .as_ref()
                        .is_some_and(|bytes| {
                            format_sha256_hex(bytes).eq_ignore_ascii_case(expected_hex)
                        });
                if !actual_matches {
                    return Err(problem("source_snapshot_changed").into());
                }
            }
            let mut observed = Vec::new();
            let mut chain_join_paths: Vec<String> = Vec::new();
            for (step_index, step) in chain.steps.iter().enumerate() {
                if matches!(step.action, ActionSpec::Extract { .. })
                    && matches!(step.status, StepStatus::Planned)
                {
                    crate::archive::preview_extract(platform, Path::new(&chain.source.path))
                        .map_err(|err| {
                            if err.message.key == "archive.bomb_suspected" {
                                CoreError::from(err.message)
                            } else {
                                CoreError::from(problem("archive_manifest_invalid"))
                            }
                        })?;
                }
                if let ActionSpec::Join { delete_parts, .. } = step.action {
                    if matches!(step.status, StepStatus::Planned) {
                        let discovered =
                            crate::split_join::discover_join_parts(platform, Path::new(&step.from))
                                .map_err(|_| CoreError::from(problem("join_parts_invalid")))?;
                        let mut step_join_manifests = std::collections::BTreeMap::new();
                        for part_path in discovered
                            .part_paths
                            .iter()
                            .chain(discovered.manifest_path.iter())
                        {
                            let raw = part_path
                                .to_str()
                                .ok_or_else(|| CoreError::from(problem("join_parts_invalid")))?;
                            let norm = checked_path(raw, true)
                                .map_err(|_| CoreError::from(problem("join_parts_invalid")))?;
                            let part_key = identity(&norm);
                            if all_planned_target_keys
                                .iter()
                                .any(|target_key| related(&part_key, target_key))
                            {
                                return Err(problem("source_target_overlap").into());
                            }
                            if delete_parts
                                && chain_source_keys
                                    .iter()
                                    .enumerate()
                                    .any(|(other_idx, src)| {
                                        other_idx != chain_index && related(&part_key, src)
                                    })
                            {
                                return Err(problem("protected_source").into());
                            }
                            if seen_join_keys.iter().any(
                                |(other_key, other_deletes, other_c, other_s)| {
                                    (*other_c, *other_s) != (chain_index, step_index)
                                        && (delete_parts || *other_deletes)
                                        && related(&part_key, other_key)
                                },
                            ) {
                                return Err(problem("protected_source").into());
                            }
                            let part_manifest = manifest(platform, Path::new(&norm))
                                .map_err(|_| CoreError::from(problem("join_parts_invalid")))?;
                            step_join_manifests.insert(norm.clone(), part_manifest);
                            chain_join_paths.push(norm);
                            seen_join_keys.push((part_key, delete_parts, chain_index, step_index));
                        }
                        join_inputs.insert((chain_index, step_index), step_join_manifests);
                    }
                }
                let step_paths = step.target_paths();
                let mut step_observed = std::collections::BTreeMap::new();
                let mut any_existing_observed = false;
                for target_path in &step_paths {
                    let target = match platform.inspect(Path::new(target_path)) {
                        Ok(_) => Some(
                            manifest(platform, Path::new(target_path))
                                .map_err(|_| CoreError::from(problem("target_authority")))?,
                        ),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                        Err(_) => return Err(problem("target_authority").into()),
                    };
                    if target.is_some() {
                        any_existing_observed = true;
                    }
                    let expected_existing = existing_map.get(&identity(target_path));
                    match (&step.conflict, &step.status) {
                        (Some(conflict), StepStatus::Planned)
                            if conflict.policy == ConflictPolicy::RenameNew =>
                        {
                            if target.is_some() {
                                return Err(problem("namespace_changed").into());
                            }
                        }
                        (Some(conflict), _) => {
                            if conflict.within_plan {
                                if target.is_some() != expected_existing.is_some() {
                                    return Err(problem("namespace_changed").into());
                                }
                            } else if conflict.policy != ConflictPolicy::RenameNew
                                && target.is_some() != expected_existing.is_some()
                            {
                                return Err(problem("namespace_changed").into());
                            }
                        }
                        (None, _) => {
                            if target.is_some() {
                                return Err(problem("namespace_changed").into());
                            }
                        }
                    }
                    if let (Some(target_manifest), Some(&expected_is_dir)) =
                        (&target, expected_existing)
                    {
                        let actual_is_dir = target_manifest.entries[Path::new("")].metadata.kind
                            == NodeKind::Directory;
                        if actual_is_dir != expected_is_dir {
                            return Err(problem("namespace_changed").into());
                        }
                    }
                    step_observed.insert((*target_path).to_owned(), target);
                }
                if !step_paths.is_empty() {
                    if let Some(conflict) = &step.conflict {
                        if !conflict.within_plan
                            && conflict.policy != ConflictPolicy::RenameNew
                            && !any_existing_observed
                        {
                            return Err(problem("namespace_changed").into());
                        }
                    }
                }
                observed.push(step_observed);
            }
            sources.push(source);
            source_audio_tags.push(
                source_audio_tags_map
                    .get(&identity(&chain.source.path))
                    .cloned()
                    .unwrap_or_default(),
            );
            let mut bound = std::collections::BTreeMap::new();
            for path in std::iter::once(chain.source.path.as_str())
                .chain(chain.steps.iter().flat_map(PlanStep::target_paths))
                .chain(chain_join_paths.iter().map(String::as_str))
            {
                for parent in Path::new(path).ancestors().skip(1) {
                    if bound.contains_key(parent) {
                        continue;
                    }
                    let m = platform
                        .inspect(parent)
                        .map_err(|_| CoreError::from(problem("ancestor_authority")))?;
                    if m.kind != NodeKind::Directory {
                        return Err(problem("ancestor_authority").into());
                    }
                    bound.insert(parent.to_owned(), m.identity);
                }
            }
            ancestors.push(bound.into_iter().collect());
            targets.push(observed);
        }
        plan.frozen = Some(Box::new(VerifiedPlan {
            profile_id: input.profile.id.clone(),
            chains: plan.chains.clone(),
            rule_ids: input.profile.rules.iter().map(|r| r.id.clone()).collect(),
            sources,
            source_audio_tags,
            targets,
            ancestors,
            join_inputs,
        }));
        Ok(plan)
    }
    /// Sources are sorted by conservative lexical identity; rule/action order is preserved.
    /// Move/Copy/Compress destination is the complete output leaf path. Compress produces
    /// an archive but continues on the original input; it never invents archive contents.
    /// Size/mtime are preservation requirements for Move/Rename/Copy, not target observations.
    /// Other metadata becomes unknown after a path change. Extract/directory mutations
    /// require manifests not represented in the current model and are explicitly refused.
    /// All observations, including namespace completeness, must be provided explicitly.
    /// Execution must revalidate the snapshot AND actual filesystem identity/authority.
    pub fn build_plan(input: &PlanInput) -> Result<ExecutionPlan, CoreError> {
        Self::build(input, false, SourceOrder::Lexical)
    }

    fn build(
        input: &PlanInput,
        verified: bool,
        order: SourceOrder,
    ) -> Result<ExecutionPlan, CoreError> {
        use crate::matcher::{Candidate, Evaluator, LazyFileContext};
        let action_count = input
            .profile
            .rules
            .iter()
            .map(|r| r.actions.len())
            .sum::<usize>();
        if input.sources.len() > 4096
            || input.existing.len() > 16384
            || input.profile.rules.len() > 1024
            || action_count > 4096
            || input
                .sources
                .len()
                .saturating_mul(action_count.max(input.profile.rules.len()))
                > 65536
        {
            return Err(problem("input_limit").into());
        }
        for rule in input.profile.rules.iter().filter(|r| r.enabled) {
            for condition in &rule.conditions {
                condition.ensure_supported()?;
            }
            for action in &rule.actions {
                action.ensure_supported()?;
                if let ActionSpec::Encrypt { secret_ref, .. }
                | ActionSpec::Decrypt { secret_ref, .. }
                | ActionSpec::Upload { secret_ref, .. }
                | ActionSpec::SendMail { secret_ref, .. } = action
                {
                    validate_secret_ref(secret_ref)?;
                }
            }
        }
        let evaluator = Evaluator::compile(&input.profile)?;
        let mut namespace = std::collections::BTreeMap::new();
        let mut sources: Vec<_> = input.sources.iter().collect();
        if order == SourceOrder::Lexical {
            sources.sort_by_key(|s| identity(&s.snapshot.path));
        }
        let mut protected = std::collections::BTreeSet::new();
        for source in &sources {
            let content = &source.content;
            if content.sha256.as_ref().is_some_and(|h| {
                h.len() != 64
                    || !h
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) || content.text.as_ref().is_some_and(|t| {
                t.len() > 1_048_576
                    || t.chars()
                        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
            }) || content.exif.len() > 64
                || content
                    .exif
                    .iter()
                    .any(|(k, v)| k.len() > 64 || v.len() > 8192)
                || content.audio_tags.len() > 16
                || content.audio_tags.values().any(|v| v.len() > 8192)
            {
                return Err(problem("content_observation_invalid").into());
            }
            let path = checked_path(&source.snapshot.path, true)?;
            let key = identity(&path);
            if !protected.insert(key.clone()) {
                return Err(problem("duplicate_source").into());
            }
            let seconds = source.snapshot.mtime_nanos.div_euclid(1_000_000_000);
            if i64::try_from(seconds).is_err() {
                return Err(problem("mtime_range").into());
            }
            namespace.insert(
                key,
                Occupant {
                    is_dir: source.snapshot.is_dir,
                    planned: false,
                    source: true,
                    aggregate: None,
                    disk_conflict: None,
                },
            );
        }
        // Overlapping source roots cannot be separately scheduled safely.
        for (index, a) in sources.iter().enumerate() {
            for b in sources.iter().skip(index + 1) {
                if related(&identity(&a.snapshot.path), &identity(&b.snapshot.path)) {
                    return Err(problem("overlapping_sources").into());
                }
            }
        }
        for entry in &input.existing {
            let path = checked_path(&entry.path, true)?;
            let key = identity(&path);
            if let Some(old) = namespace.get(&key) {
                if old.is_dir != entry.is_dir || !old.source {
                    return Err(problem("duplicate_namespace").into());
                }
            } else {
                namespace.insert(
                    key,
                    Occupant {
                        is_dir: entry.is_dir,
                        planned: false,
                        source: false,
                        aggregate: None,
                        disk_conflict: None,
                    },
                );
            }
        }
        let mut plan = ExecutionPlan {
            chains: vec![],
            requires_revalidation: true,
            frozen: None,
        };
        let mut batch_resolutions: BatchResolutions = std::collections::BTreeMap::new();
        for source in sources {
            let mut chain_namespace = namespace.clone();
            let mut current = checked_path(&source.snapshot.path, true)?;
            let modified = i64::try_from(source.snapshot.mtime_nanos.div_euclid(1_000_000_000))
                .map_err(|_| CoreError::from(problem("mtime_range")))?;
            let mut chain = PlanChain {
                source: source.snapshot.clone(),
                matches: vec![],
                steps: vec![],
                risks: vec![],
                default_selected: true,
            };
            if deceptive(&current) {
                risk(&mut chain, "risk.deceptive_executable");
            }
            let mut evaluation = evaluator.start();
            let mut alive = true;
            let mut virtualized = false;
            let mut modified_virtualized = false;
            let mut chain_aggregates = std::collections::BTreeSet::new();
            while alive {
                let context = LazyFileContext::from_observations(
                    Candidate {
                        path: &current,
                        is_dir: source.snapshot.is_dir,
                        size_bytes: source.snapshot.size,
                        created: if virtualized { None } else { source.created },
                        modified: if modified_virtualized {
                            None
                        } else {
                            Some(modified)
                        },
                        accessed: if virtualized { None } else { source.accessed },
                        read_only: if virtualized { None } else { source.read_only },
                        hidden: if virtualized { None } else { source.hidden },
                    },
                    &source.content,
                );
                let Some(hit) = evaluation.next_match(&context) else {
                    break;
                };
                let rule = &input.profile.rules[hit.rule_index];
                let rule_index = hit.rule_index;
                chain.matches.push(hit);
                for (action_index, action) in rule.actions.iter().enumerate() {
                    if !alive {
                        record_action_risks(&mut chain, action);
                        chain.steps.push(PlanStep {
                            rule_index,
                            action_index,
                            action: action.clone(),
                            from: current.clone(),
                            to: None,
                            output: PlanOutput::SideEffectOnly,
                            status: StepStatus::NotReached(problem("chain_stopped")),
                            conflict: None,
                            warnings: vec![],
                        });
                        continue;
                    }
                    let mut step = PlanStep {
                        rule_index,
                        action_index,
                        action: action.clone(),
                        from: current.clone(),
                        to: None,
                        output: PlanOutput::SideEffectOnly,
                        status: StepStatus::Planned,
                        conflict: None,
                        warnings: vec![],
                    };
                    record_action_risks(&mut chain, action);
                    let outcome = plan_action(
                        action,
                        source,
                        &current,
                        &mut step,
                        &mut chain_namespace,
                        &protected,
                        &mut batch_resolutions,
                        &mut chain_aggregates,
                        virtualized,
                        modified_virtualized,
                        verified,
                    );
                    match outcome {
                        Ok(Effect::Current(path)) => {
                            current = path;
                            virtualized = true;
                        }
                        Ok(Effect::PropertiesChanged { modified_changed }) => {
                            virtualized = true;
                            modified_virtualized |= modified_changed;
                        }
                        Ok(Effect::Gone) => alive = false,
                        Ok(Effect::Unchanged) => {}
                        Err(message) => {
                            step.status = StepStatus::Rejected(message);
                            risk(&mut chain, "planner.review_required");
                            if on_error(action) == crate::OnError::Stop {
                                alive = false;
                            }
                        }
                    }
                    if !matches!(action, ActionSpec::Delete { .. })
                        && step.target_paths().into_iter().any(deceptive)
                    {
                        risk(&mut chain, "risk.deceptive_executable");
                    }
                    if step.conflict.is_some() {
                        risk(&mut chain, "planner.review_required");
                    }
                    if step.conflict.as_ref().is_some_and(|c| {
                        matches!(
                            c.policy,
                            ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting
                        )
                    }) {
                        risk(&mut chain, "risk.replace_existing");
                    }
                    chain.steps.push(step);
                }
            }
            // Chains are optional approval units: never make a later chain depend on a
            // previous one vacating a path. Reserve every touched target across chains.
            for step in &chain.steps {
                if matches!(step.status, StepStatus::Planned) {
                    let agg = aggregate_key(&step.action);
                    let disk_conflict = step
                        .conflict
                        .as_ref()
                        .filter(|c| !c.within_plan)
                        .map(|c| c.policy);
                    for target in step.target_paths() {
                        namespace.insert(
                            identity(target),
                            Occupant {
                                is_dir: false,
                                planned: true,
                                source: false,
                                aggregate: agg.clone(),
                                disk_conflict,
                            },
                        );
                    }
                }
            }
            chain.default_selected = chain.risks.is_empty();
            plan.chains.push(chain);
        }
        Ok(plan)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AggregateKey {
    List(u8),
    Playlist(u8),
    Gallery(String),
}

fn aggregate_key(action: &ActionSpec) -> Option<AggregateKey> {
    match action {
        ActionSpec::CreateList { format, .. } => Some(AggregateKey::List(match format {
            crate::ListFormat::Txt => 0,
            crate::ListFormat::Csv => 1,
            crate::ListFormat::Json => 2,
            crate::ListFormat::Markdown => 3,
            crate::ListFormat::Html => 4,
        })),
        ActionSpec::CreatePlaylist { format, .. } => Some(AggregateKey::Playlist(match format {
            crate::PlaylistFormat::M3u8 => 0,
            crate::PlaylistFormat::Pls => 1,
        })),
        ActionSpec::CreateGallery { title, .. } => Some(AggregateKey::Gallery(title.clone())),
        _ => None,
    }
}

fn conflict_policy_tag(policy: ConflictPolicy) -> u8 {
    match policy {
        ConflictPolicy::Skip => 0,
        ConflictPolicy::RenameNew => 1,
        ConflictPolicy::Overwrite => 2,
        ConflictPolicy::TrashExisting => 3,
    }
}

#[derive(Clone, Debug)]
struct BatchResolution {
    resolved_target: String,
    conflict: Option<Conflict>,
    skipped: bool,
}
type BatchResolutions = std::collections::BTreeMap<(String, AggregateKey, u8), BatchResolution>;

#[derive(Clone)]
struct Occupant {
    is_dir: bool,
    planned: bool,
    source: bool,
    aggregate: Option<AggregateKey>,
    disk_conflict: Option<ConflictPolicy>,
}
type Namespace = std::collections::BTreeMap<String, Occupant>;
enum Effect {
    Current(String),
    PropertiesChanged { modified_changed: bool },
    Gone,
    Unchanged,
}
fn problem(reason: &str) -> LocalizedMessage {
    let mut m = LocalizedMessage::new("planner.rejected");
    m.params.insert("reason".into(), serde_json::json!(reason));
    m
}
fn risk(chain: &mut PlanChain, key: &str) {
    if !chain.risks.iter().any(|m| m.key == key) {
        chain.risks.push(LocalizedMessage::new(key));
    }
}
fn record_action_risks(chain: &mut PlanChain, action: &ActionSpec) {
    match action {
        ActionSpec::Delete {
            permanent: true, ..
        } => risk(chain, "risk.permanent_delete"),
        ActionSpec::OpenWith { .. } => risk(chain, "risk.external_script"),
        ActionSpec::Print { .. } => risk(chain, "risk.print_action"),
        // 修改点(S6-01): Upload 与 SendMail 强制标高危（预览默认不选、需二次审批、Auto 监控转 Review）
        ActionSpec::Upload { .. } => risk(chain, "risk.network_upload"),
        ActionSpec::SendMail { .. } => risk(chain, "risk.network_mail"),
        ActionSpec::Encrypt {
            delete_source: true,
            ..
        }
        | ActionSpec::Decrypt {
            delete_source: true,
            ..
        }
        | ActionSpec::Split {
            delete_source: true,
            ..
        }
        | ActionSpec::Join {
            delete_parts: true, ..
        } => risk(chain, "risk.delete_source"),
        _ => {}
    }
}
fn on_error(action: &ActionSpec) -> crate::OnError {
    match action {
        ActionSpec::Move { on_error, .. }
        | ActionSpec::Copy { on_error, .. }
        | ActionSpec::Rename { on_error, .. }
        | ActionSpec::Delete { on_error, .. }
        | ActionSpec::Ignore { on_error }
        | ActionSpec::Compress { on_error, .. }
        | ActionSpec::Extract { on_error, .. }
        | ActionSpec::Encrypt { on_error, .. }
        | ActionSpec::Decrypt { on_error, .. }
        | ActionSpec::Split { on_error, .. }
        | ActionSpec::Join { on_error, .. }
        | ActionSpec::CreateShortcut { on_error, .. }
        | ActionSpec::CopyToClipboard { on_error, .. }
        | ActionSpec::ChangeProperties { on_error, .. }
        | ActionSpec::Print { on_error }
        | ActionSpec::OpenWith { on_error, .. }
        | ActionSpec::CreateList { on_error, .. }
        | ActionSpec::CreatePlaylist { on_error, .. }
        | ActionSpec::CreateGallery { on_error, .. }
        | ActionSpec::Upload { on_error, .. }
        | ActionSpec::SendMail { on_error, .. } => *on_error,
        ActionSpec::Unknown(_) => crate::OnError::Stop,
    }
}
#[allow(clippy::too_many_arguments)]
fn plan_action(
    action: &ActionSpec,
    source: &PlanSource,
    current: &str,
    step: &mut PlanStep,
    namespace: &mut Namespace,
    protected: &std::collections::BTreeSet<String>,
    batch_resolutions: &mut BatchResolutions,
    chain_aggregates: &mut std::collections::BTreeSet<String>,
    virtualized: bool,
    modified_virtualized: bool,
    verified: bool,
) -> Result<Effect, LocalizedMessage> {
    use crate::{ContinueWith, Template, TemplateContext, TemplateMode};
    if !verified
        && source.snapshot.is_dir
        && matches!(
            action,
            ActionSpec::Move { .. }
                | ActionSpec::Copy { .. }
                | ActionSpec::Rename { .. }
                | ActionSpec::Delete { .. }
                | ActionSpec::Compress { .. }
                | ActionSpec::Extract { .. }
        )
    {
        return Err(problem("directory_manifest_required"));
    }

    // Side-effect-only and non-standard actions handled before single-target path resolution.
    match action {
        ActionSpec::Delete { permanent, .. } => {
            if verified && !permanent {
                // Owned isolation handoff, never an unchecked path-based recycle operation.
                let (parent, name) = current
                    .rsplit_once('/')
                    .ok_or_else(|| problem("source_path"))?;
                let component = quarantine_component(current, name, &source.snapshot);
                let component_literal = component.replace('{', "{{").replace('}', "}}");
                Template::parse(&component_literal)
                    .and_then(|t| t.expand(&TemplateContext::default(), TemplateMode::Rename))
                    .map_err(|e| e.message)?;
                let isolation =
                    checked_path(&format!("{parent}/{component}"), true).map_err(|e| e.message)?;
                if namespace.contains_key(&identity(&isolation)) {
                    return Err(problem("quarantine_conflict"));
                }
                step.to = Some(isolation);
            }
            namespace.remove(&identity(current));
            return Ok(Effect::Gone);
        }
        ActionSpec::Ignore { .. } | ActionSpec::CopyToClipboard { .. } => {
            return Ok(Effect::Unchanged);
        }
        ActionSpec::ChangeProperties {
            read_only,
            hidden,
            modified_unix_seconds,
            ..
        } => {
            validate_change_properties(*read_only, *hidden, *modified_unix_seconds)
                .map_err(|e| e.message)?;
            return Ok(Effect::PropertiesChanged {
                modified_changed: modified_unix_seconds.is_some(),
            });
        }
        ActionSpec::Print { .. } => {
            if source.snapshot.is_dir {
                return Err(problem("regular_file_required"));
            }
            if is_blocked_print_target(current) {
                return Err(problem("print_target_blocked"));
            }
            return Ok(Effect::Unchanged);
        }
        ActionSpec::OpenWith {
            executable,
            arguments,
            ..
        } => {
            validate_open_with(executable, arguments).map_err(|e| e.message)?;
            return Ok(Effect::Unchanged);
        }
        ActionSpec::Extract { .. } if !verified => {
            return Err(problem("extraction_manifest_required"));
        }
        ActionSpec::Unknown(_) => return Err(problem("unsupported_action")),
        ActionSpec::Encrypt { .. }
        | ActionSpec::Decrypt { .. }
        | ActionSpec::Split { .. }
        | ActionSpec::Join { .. }
        | ActionSpec::Upload { .. }
            if source.snapshot.is_dir =>
        {
            return Err(problem("regular_file_required"));
        }
        ActionSpec::SendMail {
            attach_source: true,
            ..
        } if source.snapshot.is_dir => {
            return Err(problem("regular_file_required"));
        }
        ActionSpec::Join { .. } if virtualized => {
            return Err(problem("join_parts_invalid"));
        }
        ActionSpec::CreateShortcut {
            arguments,
            description,
            ..
        } => {
            validate_shortcut_params(arguments, description).map_err(|e| e.message)?;
        }
        _ => {}
    }

    let (parent_path, filename) = current
        .rsplit_once('/')
        .ok_or_else(|| problem("source_path"))?;
    let seconds = i64::try_from(source.snapshot.mtime_nanos.div_euclid(1_000_000_000)).ok();
    let datetime = |seconds| chrono::DateTime::from_timestamp(seconds, 0).map(|t| t.naive_utc());
    let context = TemplateContext {
        filename,
        parent: parent_path.rsplit('/').next(),
        date: source.date,
        created: source.created.and_then(datetime),
        modified: if modified_virtualized {
            None
        } else {
            seconds.and_then(datetime)
        },
        counter: source.counter,
        hash: source.content.sha256.as_deref(),
        id3: (!source.content.audio_tags.is_empty()).then_some(&source.content.audio_tags),
        exif: (!source.content.exif.is_empty()).then_some(&source.content.exif),
    };
    let from_key = identity(current);

    // 修改点(S6-01 + Phase B1): 规划强制加密网络动作（Upload / SendMail），输出仅写入 PlanOutput::RemoteTarget 且 step.to = None
    if let ActionSpec::Upload {
        protocol,
        host,
        port,
        username,
        remote_path,
        secret_ref,
        host_key_sha256,
        tls_cert_sha256,
        overwrite,
        on_error,
    } = action
    {
        if source.snapshot.size > crate::MAX_UPLOAD_BYTES {
            return Err(problem("upload_size_limit"));
        }
        let expanded_remote = validate_upload_spec(
            *protocol,
            host,
            *port,
            username,
            remote_path,
            host_key_sha256.as_deref(),
            tls_cert_sha256.as_deref(),
            &context,
        )
        .map_err(|e| e.message)?;
        let scheme = match protocol {
            crate::UploadProtocol::Sftp => "sftp",
            crate::UploadProtocol::FtpsExplicit | crate::UploadProtocol::FtpsImplicit => "ftps",
        };
        let host_display = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let remote_display = if expanded_remote.starts_with('/') {
            expanded_remote.clone()
        } else {
            format!("/{expanded_remote}")
        };
        step.to = None;
        step.output =
            PlanOutput::RemoteTarget(format!("{scheme}://{host_display}:{port}{remote_display}"));
        step.action = ActionSpec::Upload {
            protocol: *protocol,
            host: host.clone(),
            port: *port,
            username: username.clone(),
            remote_path: expanded_remote,
            secret_ref: secret_ref.clone(),
            host_key_sha256: host_key_sha256.clone(),
            tls_cert_sha256: tls_cert_sha256.clone(),
            overwrite: *overwrite,
            on_error: *on_error,
        };
        return Ok(Effect::Unchanged);
    }

    if let ActionSpec::SendMail {
        security,
        host,
        port,
        username,
        from,
        to,
        subject,
        body,
        attach_source,
        secret_ref,
        on_error,
    } = action
    {
        if *attach_source && source.snapshot.size > crate::MAX_MAIL_ATTACHMENT_BYTES {
            return Err(problem("mail_attachment_limit"));
        }
        let (expanded_subject, expanded_body) =
            validate_send_mail_spec(host, *port, username, from, to, subject, body, &context)
                .map_err(|e| e.message)?;
        let scheme = match security {
            crate::SmtpSecurity::Smtps => "smtps",
            crate::SmtpSecurity::StartTls => "smtp+starttls",
        };
        let host_display = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let first_rcpt = to.first().map(String::as_str).unwrap_or_default();
        let rcpt_summary = if to.len() > 1 {
            format!("{first_rcpt} (+{})", to.len() - 1)
        } else {
            first_rcpt.to_owned()
        };
        step.to = None;
        step.output = PlanOutput::RemoteTarget(format!(
            "{scheme}://{host_display}:{port} -> {rcpt_summary}"
        ));
        step.action = ActionSpec::SendMail {
            security: *security,
            host: host.clone(),
            port: *port,
            username: username.clone(),
            from: from.clone(),
            to: to.clone(),
            subject: expanded_subject,
            body: expanded_body,
            attach_source: *attach_source,
            secret_ref: secret_ref.clone(),
            on_error: *on_error,
        };
        return Ok(Effect::Unchanged);
    }

    // Multi-output action: Split produces `{stem}.part0001..N` plus `{filename}.hajimi.parts.json`.
    if let ActionSpec::Split {
        destination_dir,
        chunk_bytes,
        delete_source,
        conflict_policy,
        ..
    } = action
    {
        if *chunk_bytes < crate::split_join::MIN_CHUNK_BYTES {
            return Err(problem("invalid_chunk_size"));
        }
        let expanded = Template::parse(destination_dir)
            .and_then(|t| t.expand(&context, TemplateMode::Destination))
            .map_err(|e| e.message)?;
        step.warnings = expanded.warnings;
        let dest_dir = checked_path(&expanded.value, false).map_err(|e| e.message)?;
        let split_plan = crate::split_join::discover_split_targets(
            std::path::Path::new(current),
            source.snapshot.size,
            std::path::Path::new(&dest_dir),
            *chunk_bytes,
        )
        .map_err(|err| {
            if err.message.key == "split_join.too_many_parts" {
                err.message
            } else if err.message.key == "split_join.invalid_chunk_size" {
                problem("invalid_chunk_size")
            } else {
                problem("target_path")
            }
        })?;
        let mut all_paths = Vec::with_capacity(split_plan.part_paths.len() + 1);
        for p in &split_plan.part_paths {
            let raw = p.to_str().ok_or_else(|| problem("target_path"))?;
            all_paths.push(checked_path(raw, false).map_err(|e| e.message)?);
        }
        let manifest_raw = split_plan
            .manifest_path
            .to_str()
            .ok_or_else(|| problem("target_path"))?;
        let manifest_path = checked_path(manifest_raw, false).map_err(|e| e.message)?;
        all_paths.push(manifest_path.clone());
        step.to = Some(manifest_path);
        step.output = PlanOutput::LocalMulti(all_paths.clone());

        let mut collisions: Vec<Occupant> = Vec::new();
        for target_path in &all_paths {
            let key = identity(target_path);
            if related(&from_key, &key) {
                return Err(problem("source_target_overlap"));
            }
            if protected.iter().any(|p| related(p, &key)) {
                return Err(problem("protected_source"));
            }
            check_namespace_ancestors(namespace, &key)?;
            if let Some(occupied) = namespace.get(&key) {
                collisions.push(occupied.clone());
            }
        }
        if !collisions.is_empty() {
            step.conflict = Some(Conflict {
                policy: *conflict_policy,
                within_plan: collisions.iter().any(|o| o.planned),
            });
            match conflict_policy {
                ConflictPolicy::Skip => {
                    step.status = StepStatus::Skipped;
                    return Ok(Effect::Unchanged);
                }
                ConflictPolicy::RenameNew => {
                    return Err(problem("split_rename_unsupported"));
                }
                ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting => {
                    if collisions.iter().any(|o| o.planned || o.source) {
                        return Err(problem("planned_target_protected"));
                    }
                    if collisions.iter().any(|o| o.is_dir) {
                        return Err(problem("target_is_directory"));
                    }
                }
            }
        }
        for target_path in &all_paths {
            namespace.insert(
                identity(target_path),
                Occupant {
                    is_dir: false,
                    planned: true,
                    source: false,
                    aggregate: None,
                    disk_conflict: None,
                },
            );
        }
        if *delete_source {
            namespace.remove(&from_key);
            return Ok(Effect::Gone);
        }
        return Ok(Effect::Unchanged);
    }

    // Batch-aggregate actions (`CreateList`, `CreatePlaylist`, `CreateGallery`):
    // multiple chains with the same target and aggregate signature share one output file.
    if let Some(agg_key) = aggregate_key(action) {
        let (template, policy) = match action {
            ActionSpec::CreateList {
                destination,
                conflict_policy,
                ..
            }
            | ActionSpec::CreatePlaylist {
                destination,
                conflict_policy,
                ..
            }
            | ActionSpec::CreateGallery {
                destination,
                conflict_policy,
                ..
            } => (destination, *conflict_policy),
            _ => return Err(problem("unsupported_action")),
        };
        let expanded = Template::parse(template)
            .and_then(|t| t.expand(&context, TemplateMode::Destination))
            .map_err(|e| e.message)?;
        step.warnings = expanded.warnings;
        let raw_target = checked_path(&expanded.value, false).map_err(|e| e.message)?;
        let raw_key = identity(&raw_target);
        if related(&from_key, &raw_key) {
            return Err(problem("source_target_overlap"));
        }
        if protected.iter().any(|p| related(p, &raw_key)) {
            return Err(problem("protected_source"));
        }
        let res_key = (
            raw_key.clone(),
            agg_key.clone(),
            conflict_policy_tag(policy),
        );
        let same_chain_res = batch_resolutions.get(&res_key).is_some_and(|res| {
            !res.skipped && chain_aggregates.contains(&identity(&res.resolved_target))
        });
        if !same_chain_res {
            if let Some(existing_res) = batch_resolutions.get(&res_key).cloned() {
                let resolved_key = identity(&existing_res.resolved_target);
                if related(&from_key, &resolved_key) {
                    return Err(problem("source_target_overlap"));
                }
                if protected.iter().any(|p| related(p, &resolved_key)) {
                    return Err(problem("protected_source"));
                }
                check_namespace_ancestors(namespace, &resolved_key)?;
                if let Some(occ) = namespace.get(&resolved_key) {
                    if occ.planned && occ.aggregate.as_ref() != Some(&agg_key) {
                        return Err(problem("planned_target_protected"));
                    }
                }
                step.to = Some(existing_res.resolved_target.clone());
                step.output = PlanOutput::BatchAggregate(existing_res.resolved_target.clone());
                step.conflict = existing_res.conflict;
                if existing_res.skipped {
                    step.status = StepStatus::Skipped;
                    return Ok(Effect::Unchanged);
                }
                chain_aggregates.insert(resolved_key.clone());
                namespace.insert(
                    resolved_key,
                    Occupant {
                        is_dir: false,
                        planned: true,
                        source: false,
                        aggregate: Some(agg_key),
                        disk_conflict: step
                            .conflict
                            .as_ref()
                            .filter(|c| !c.within_plan)
                            .map(|c| c.policy),
                    },
                );
                return Ok(Effect::Unchanged);
            }
        }

        let mut target = raw_target;
        step.to = Some(target.clone());
        step.output = PlanOutput::BatchAggregate(target.clone());
        check_namespace_ancestors(namespace, &raw_key)?;
        if let Some(occupied) = namespace.get(&raw_key).cloned() {
            let same_chain_target = same_chain_res || chain_aggregates.contains(&raw_key);
            let compatible_planned = !same_chain_target
                && occupied.planned
                && occupied.aggregate.as_ref() == Some(&agg_key)
                && occupied.disk_conflict.is_none();
            if !compatible_planned {
                let within_plan = occupied.planned || same_chain_target;
                step.conflict = Some(Conflict {
                    policy,
                    within_plan,
                });
                match policy {
                    ConflictPolicy::Skip => {
                        step.status = StepStatus::Skipped;
                        if !within_plan {
                            batch_resolutions.insert(
                                res_key,
                                BatchResolution {
                                    resolved_target: target,
                                    conflict: step.conflict.clone(),
                                    skipped: true,
                                },
                            );
                        }
                        return Ok(Effect::Unchanged);
                    }
                    ConflictPolicy::RenameNew => {
                        target = find_rename_target(&target, false, namespace, protected)?;
                        step.to = Some(target.clone());
                        step.output = PlanOutput::BatchAggregate(target.clone());
                    }
                    ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting => {
                        if within_plan || occupied.source {
                            return Err(problem("planned_target_protected"));
                        }
                        if occupied.is_dir {
                            return Err(problem("target_is_directory"));
                        }
                    }
                }
            }
        }
        let final_key = identity(&target);
        chain_aggregates.insert(final_key.clone());
        namespace.insert(
            final_key,
            Occupant {
                is_dir: false,
                planned: true,
                source: false,
                aggregate: Some(agg_key),
                disk_conflict: step
                    .conflict
                    .as_ref()
                    .filter(|c| !c.within_plan)
                    .map(|c| c.policy),
            },
        );
        if !step.conflict.as_ref().is_some_and(|c| c.within_plan) {
            batch_resolutions.insert(
                res_key,
                BatchResolution {
                    resolved_target: target,
                    conflict: step.conflict.clone(),
                    skipped: false,
                },
            );
        }
        return Ok(Effect::Unchanged);
    }

    let (template, policy, mode) = match action {
        ActionSpec::Move {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::Copy {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::Compress {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::Extract {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::Encrypt {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::Decrypt {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::Join {
            destination,
            conflict_policy,
            ..
        }
        | ActionSpec::CreateShortcut {
            destination,
            conflict_policy,
            ..
        } => (destination, *conflict_policy, TemplateMode::Destination),
        ActionSpec::Rename {
            template,
            conflict_policy,
            ..
        } => (template, *conflict_policy, TemplateMode::Rename),
        _ => return Err(problem("unsupported_action")),
    };
    let expanded = Template::parse(template)
        .and_then(|t| t.expand(&context, mode))
        .map_err(|e| e.message)?;
    step.warnings = expanded.warnings;
    let path = if mode == TemplateMode::Rename {
        format!("{parent_path}/{}", expanded.value)
    } else {
        expanded.value
    };
    let mut target = checked_path(&path, false).map_err(|e| e.message)?;
    if matches!(action, ActionSpec::CreateShortcut { .. }) && !has_lnk_extension(&target) {
        return Err(problem("invalid_shortcut_extension"));
    }
    step.to = Some(target.clone());
    step.output = PlanOutput::LocalFile(target.clone());
    let key = identity(&target);
    if related(&from_key, &key) {
        return Err(problem("source_target_overlap"));
    }
    // A directory's children and every input source remain protected, even after a virtual move.
    if protected.iter().any(|p| related(p, &key)) {
        return Err(problem("protected_source"));
    }
    let produces_dir = match action {
        ActionSpec::Extract { .. } => true,
        ActionSpec::Compress { .. }
        | ActionSpec::Encrypt { .. }
        | ActionSpec::Decrypt { .. }
        | ActionSpec::Join { .. }
        | ActionSpec::CreateShortcut { .. } => false,
        _ => source.snapshot.is_dir,
    };
    check_namespace_ancestors(namespace, &key)?;
    if let Some(occupied) = namespace.get(&key) {
        step.conflict = Some(Conflict {
            policy,
            within_plan: occupied.planned,
        });
        match policy {
            ConflictPolicy::Skip => {
                step.status = StepStatus::Skipped;
                return Ok(Effect::Unchanged);
            }
            ConflictPolicy::RenameNew => {
                target = find_rename_target(&target, produces_dir, namespace, protected)?;
                step.to = Some(target.clone());
                step.output = PlanOutput::LocalFile(target.clone());
            }
            ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting => {
                if occupied.planned || occupied.source {
                    return Err(problem("planned_target_protected"));
                }
                if occupied.is_dir {
                    return Err(problem("target_is_directory"));
                }
            }
        }
    }
    let removes_source = matches!(
        action,
        ActionSpec::Move { .. }
            | ActionSpec::Rename { .. }
            | ActionSpec::Encrypt {
                delete_source: true,
                ..
            }
            | ActionSpec::Decrypt {
                delete_source: true,
                ..
            }
            | ActionSpec::Join {
                delete_parts: true,
                ..
            }
    );
    if removes_source {
        namespace.remove(&from_key);
    }
    namespace.insert(
        identity(&target),
        Occupant {
            is_dir: produces_dir,
            planned: true,
            source: false,
            aggregate: None,
            disk_conflict: None,
        },
    );
    let moves = matches!(action, ActionSpec::Move { .. } | ActionSpec::Rename { .. });
    if moves
        || matches!(
            action,
            ActionSpec::Copy {
                continue_with: ContinueWith::Copy,
                ..
            }
        )
    {
        Ok(Effect::Current(target))
    } else if removes_source {
        Ok(Effect::Gone)
    } else {
        Ok(Effect::Unchanged)
    }
}

fn check_namespace_ancestors(namespace: &Namespace, key: &str) -> Result<(), LocalizedMessage> {
    for (path, occupied) in namespace.iter() {
        if path != key
            && related(path, key)
            && !(key.starts_with(&format!("{path}/")) && occupied.is_dir && !occupied.planned)
        {
            return Err(problem("namespace_ancestor_conflict"));
        }
    }
    Ok(())
}

fn find_rename_target(
    target: &str,
    produces_dir: bool,
    namespace: &Namespace,
    protected: &std::collections::BTreeSet<String>,
) -> Result<String, LocalizedMessage> {
    let (parent, name) = target
        .rsplit_once('/')
        .ok_or_else(|| problem("target_path"))?;
    let (stem, extension) = if produces_dir {
        (name, String::new())
    } else {
        let split = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty());
        split.map_or((name, String::new()), |(stem, ext)| {
            (stem, format!(".{ext}"))
        })
    };
    let mut replacement = None;
    for number in 1..=16384 {
        let candidate = format!("{parent}/{stem} ({number}){extension}");
        let candidate_key = identity(&candidate);
        if !namespace.keys().any(|p| {
            related(p, &candidate_key)
                && !(candidate_key.starts_with(&format!("{p}/"))
                    && namespace[p].is_dir
                    && !namespace[p].planned)
        }) && !protected.iter().any(|p| related(p, &candidate_key))
        {
            replacement = Some(candidate);
            break;
        }
    }
    let chosen = replacement.ok_or_else(|| problem("rename_limit"))?;
    checked_path(&chosen, false).map_err(|e| e.message)
}

/// Iteratively discover occupied destination leaves (including `RenameNew` suffixes
/// and multi-step chains) until a fixed point is reached. Populates `input.existing`
/// with every newly discovered occupied path without introducing duplicates.
pub fn discover_targets_fixed_point(
    input: &mut PlanInput,
    platform: &dyn crate::fs_ops::FsPlatform,
) -> Result<ExecutionPlan, CoreError> {
    discover_targets_fixed_point_in_order(input, platform, SourceOrder::Lexical)
}

pub fn discover_targets_fixed_point_in_order(
    input: &mut PlanInput,
    platform: &dyn crate::fs_ops::FsPlatform,
    order: SourceOrder,
) -> Result<ExecutionPlan, CoreError> {
    use crate::fs_ops::NodeKind;
    use std::collections::HashSet;
    use std::io;
    use std::path::Path;

    let mut seen: HashSet<String> = input
        .existing
        .iter()
        .map(|entry| identity(&entry.path))
        .chain(input.sources.iter().map(|s| identity(&s.snapshot.path)))
        .collect();
    let mut probed: HashSet<String> = seen.clone();
    loop {
        let preview = Planner::build(input, true, order)?;
        let mut changed = false;
        for target in preview
            .chains
            .iter()
            .flat_map(|chain| &chain.steps)
            .flat_map(PlanStep::target_paths)
        {
            let key = identity(target);
            if !probed.insert(key.clone()) {
                continue;
            }
            match platform.inspect(Path::new(target)) {
                Ok(node) => {
                    if seen.insert(key) {
                        input.existing.push(NamespaceEntry {
                            path: target.to_owned(),
                            is_dir: node.kind == NodeKind::Directory,
                        });
                        changed = true;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {
                    return Err(CoreError::from(LocalizedMessage::new(
                        "watch.namespace_unavailable",
                    )));
                }
            }
        }
        if !changed {
            return Ok(preview);
        }
    }
}

fn format_sha256_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

// Conservative case-insensitive identity on ALL hosts: may over-report collisions, never authorizes aliases.
fn identity(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}
fn related(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}
fn checked_path(path: &str, allow_bidi: bool) -> Result<String, CoreError> {
    // shortcut: only normalized POSIX/drive-absolute paths, add UNC after executor identity support.
    let path = path.replace('\\', "/");
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/";
    if path.len() > 4096 || path.starts_with("//") || (!drive && !path.starts_with('/')) {
        return Err(problem("absolute_path_required").into());
    }
    let rest = if drive { &path[3..] } else { &path[1..] };
    if rest.is_empty() || rest.split('/').any(|p| p.is_empty()) {
        return Err(problem("normalized_leaf_path_required").into());
    }
    // Existing source/namespace paths may contain BiDi control chars on disk; allow inspecting
    // them so deceptive() flags risk.deceptive_executable, while rejecting BiDi in generated targets.
    let validated = if allow_bidi {
        path.chars()
            .map(|ch| {
                if crate::template::is_bidi_control(ch) {
                    '_'
                } else {
                    ch
                }
            })
            .collect::<String>()
    } else {
        path.clone()
    };
    // Escape braces so existing template validation checks literal components without interpolation.
    let literal = validated.replace('{', "{{").replace('}', "}}");
    crate::Template::parse(&literal)?.expand(
        &crate::TemplateContext::default(),
        crate::TemplateMode::Destination,
    )?;
    Ok(path)
}
fn quarantine_component(current: &str, name: &str, snapshot: &SourceSnapshot) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let mut hasher = Sha256::new();
    hasher.update(current.as_bytes());
    hasher.update([0]);
    hasher.update(snapshot.size.to_le_bytes());
    hasher.update(snapshot.mtime_nanos.to_le_bytes());
    let digest = hasher.finalize();
    let mut prefix = String::from(".hajimi-q-");
    for byte in &digest[..8] {
        let _ = write!(&mut prefix, "{byte:02x}");
    }
    // ".hajimi-q-" (10) + 16 hex = 26 UTF-16 units; reserve 1 for '-' -> 228 remaining <= 255.
    const MAX_SUFFIX_UTF16: usize = 255 - 27;
    let mut suffix = String::new();
    let mut utf16_len = 0usize;
    for ch in name.chars() {
        let safe = if ch.is_control()
            || crate::template::is_bidi_control(ch)
            || "<>:\"/\\|?*".contains(ch)
        {
            '_'
        } else {
            ch
        };
        let units = safe.len_utf16();
        if utf16_len + units > MAX_SUFFIX_UTF16 {
            break;
        }
        suffix.push(safe);
        utf16_len += units;
    }
    let suffix = suffix.trim_end_matches(['.', ' ']);
    if suffix.is_empty() {
        prefix
    } else {
        format!("{prefix}-{suffix}")
    }
}
fn deceptive(path: &str) -> bool {
    let raw_name = path.rsplit(['/', '\\']).next().unwrap_or_default();
    if raw_name.chars().any(crate::template::is_bidi_control) {
        return true;
    }
    let name = raw_name.to_lowercase();
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    stem.contains('.')
        && matches!(
            extension,
            "exe"
                | "com"
                | "bat"
                | "cmd"
                | "ps1"
                | "scr"
                | "msi"
                | "pif"
                | "vbs"
                | "js"
                | "lnk"
                | "hta"
                | "wsf"
                | "wsh"
                | "jse"
                | "vbe"
                | "cpl"
                | "msc"
                | "msp"
                | "mst"
                | "jar"
                | "reg"
                | "scf"
                | "url"
                | "chm"
                | "inf"
        )
}

const BLOCKED_PRINT_EXTENSIONS: &[&str] = &[
    "ade", "adp", "appx", "bat", "chm", "cmd", "com", "cpl", "dll", "drv", "exe", "hta", "img",
    "inf", "ins", "iso", "isp", "jar", "jnlp", "js", "jse", "lnk", "msc", "msi", "msix", "msp",
    "mst", "ocx", "pif", "pl", "ps1", "psd1", "psm1", "py", "rb", "reg", "scf", "scr", "sct", "sh",
    "shb", "shs", "sys", "url", "vb", "vbe", "vbs", "vhd", "vhdx", "wsc", "wsf", "wsh",
];

/// Single authoritative blocklist of Windows shells, script hosts, interpreters, and LOLBins
/// that MUST NOT be imported or launched through `OpenWith`.
pub const BLOCKED_OPEN_WITH_EXECUTABLES: &[&str] = &[
    "bash.exe",
    "certutil.exe",
    "cmd.exe",
    "cmstp.exe",
    "conhost.exe",
    "control.exe",
    "cscript.exe",
    "curl.exe",
    "explorer.exe",
    "forfiles.exe",
    "git-bash.exe",
    "hh.exe",
    "installutil.exe",
    "mmc.exe",
    "msbuild.exe",
    "mshta.exe",
    "msiexec.exe",
    "node.exe",
    "odbcconf.exe",
    "pcalua.exe",
    "powershell.exe",
    "pwsh.exe",
    "py.exe",
    "python.exe",
    "pythonw.exe",
    "regsvr32.exe",
    "rundll32.exe",
    "schtasks.exe",
    "sh.exe",
    "ssh.exe",
    "tar.exe",
    "wmic.exe",
    "wscript.exe",
    "wsl.exe",
    "wslhost.exe",
    "wt.exe",
];

const MAX_SHORTCUT_TEXT_UTF16: usize = 32_000;
const MAX_OPEN_WITH_CMD_LINE_UTF16: usize = 32_767;
const WINDOWS_TO_UNIX_EPOCH_SECS: i128 = 11_644_473_600;
const WINDOWS_TICKS_PER_SECOND: i128 = 10_000_000;

fn validate_change_properties(
    read_only: Option<bool>,
    hidden: Option<bool>,
    modified_unix_seconds: Option<i64>,
) -> Result<(), CoreError> {
    if read_only.is_none() && hidden.is_none() && modified_unix_seconds.is_none() {
        return Err(problem("empty_properties_update").into());
    }
    if let Some(secs) = modified_unix_seconds {
        let valid = i128::from(secs)
            .checked_add(WINDOWS_TO_UNIX_EPOCH_SECS)
            .filter(|&win_secs| win_secs > 0)
            .and_then(|win_secs| win_secs.checked_mul(WINDOWS_TICKS_PER_SECOND))
            .is_some_and(|ticks| ticks > 0 && ticks <= i128::from(i64::MAX));
        if !valid {
            return Err(problem("mtime_range").into());
        }
    }
    Ok(())
}

fn validate_open_with(executable: &str, arguments: &[String]) -> Result<(), CoreError> {
    if executable.is_empty()
        || executable
            .chars()
            .any(|c| c.is_control() || crate::template::is_bidi_control(c))
    {
        return Err(problem("invalid_executable").into());
    }
    let normalized = checked_path(executable, false).map_err(|_| problem("invalid_executable"))?;
    let leaf = normalized
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::from(problem("invalid_executable")))?;
    let has_exe = leaf
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("exe"));
    if !has_exe
        || BLOCKED_OPEN_WITH_EXECUTABLES
            .iter()
            .any(|blocked| leaf.eq_ignore_ascii_case(blocked))
    {
        return Err(problem("invalid_executable").into());
    }
    let mut cmd_utf16 = normalized.encode_utf16().count().saturating_add(3);
    for arg in arguments {
        if arg
            .chars()
            .any(|c| c.is_control() || crate::template::is_bidi_control(c))
        {
            return Err(problem("invalid_arguments").into());
        }
        cmd_utf16 = cmd_utf16
            .saturating_add(arg.encode_utf16().count())
            .saturating_add(3);
        if cmd_utf16 > MAX_OPEN_WITH_CMD_LINE_UTF16 {
            return Err(problem("invalid_arguments").into());
        }
    }
    Ok(())
}

fn validate_shortcut_params(arguments: &str, description: &str) -> Result<(), CoreError> {
    let invalid = |s: &str| {
        s.encode_utf16().count() >= MAX_SHORTCUT_TEXT_UTF16
            || s.chars()
                .any(|c| c.is_control() || crate::template::is_bidi_control(c))
    };
    if invalid(arguments) || invalid(description) {
        return Err(problem("invalid_arguments").into());
    }
    Ok(())
}

fn has_lnk_extension(path: &str) -> bool {
    let leaf = path.rsplit(['/', '\\']).next().unwrap_or_default();
    leaf.rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("lnk"))
}

fn is_blocked_print_target(path: &str) -> bool {
    let leaf = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let Some((_, ext)) = leaf.rsplit_once('.') else {
        return true;
    };
    ext.is_empty()
        || BLOCKED_PRINT_EXTENSIONS
            .iter()
            .any(|blocked| ext.eq_ignore_ascii_case(blocked))
}

// 修改点(S6-01): Upload 动作静态与规划期统一校验，返回展开并规范化后的 POSIX 远程路径
// 修改点(Phase B1): 支持 FTPS 可选 tls_cert_sha256 证书指纹固定（SFTP 仍禁止传入 tls_cert_sha256）
#[allow(clippy::too_many_arguments)]
fn validate_upload_spec(
    protocol: crate::UploadProtocol,
    host: &str,
    port: u16,
    username: &str,
    remote_path: &str,
    host_key_sha256: Option<&str>,
    tls_cert_sha256: Option<&str>,
    context: &crate::TemplateContext<'_>,
) -> Result<String, CoreError> {
    crate::validate_network_host(host)?;
    if port == 0 {
        return Err(problem("invalid_network_port").into());
    }
    if username.is_empty()
        || username.len() > 256
        || username.trim() != username
        || username.chars().any(char::is_control)
    {
        return Err(problem("invalid_network_username").into());
    }
    match protocol {
        crate::UploadProtocol::Sftp => {
            let Some(pin) = host_key_sha256 else {
                return Err(LocalizedMessage::new("network.host_key_required").into());
            };
            crate::parse_host_key_sha256(pin)?;
            if tls_cert_sha256.is_some_and(|v| !v.trim().is_empty()) {
                return Err(LocalizedMessage::new("network.tls_cert_unexpected").into());
            }
        }
        crate::UploadProtocol::FtpsExplicit | crate::UploadProtocol::FtpsImplicit => {
            if host_key_sha256.is_some_and(|v| !v.trim().is_empty()) {
                return Err(LocalizedMessage::new("network.host_key_unexpected").into());
            }
            if let Some(pin) = tls_cert_sha256.map(str::trim).filter(|v| !v.is_empty()) {
                // 修改点(A-P1-4): 非法 FTPS 证书指纹返回专属错误键 network.tls_cert_invalid，避免报 SSH 文案
                crate::parse_host_key_sha256(pin).map_err(|_| {
                    CoreError::from(LocalizedMessage::new("network.tls_cert_invalid"))
                })?;
            }
        }
    }
    let expanded = crate::Template::parse(remote_path)?
        .expand(context, crate::TemplateMode::Destination)?
        .value;
    crate::normalize_remote_path(&expanded)
}

// 修改点(S6-01): SendMail 动作静态与规划期统一校验，防 CRLF 头注入与超长文本，返回展开后的主题与正文
#[allow(clippy::too_many_arguments)]
fn validate_send_mail_spec(
    host: &str,
    port: u16,
    username: &str,
    from: &str,
    to: &[String],
    subject: &str,
    body: &str,
    context: &crate::TemplateContext<'_>,
) -> Result<(String, String), CoreError> {
    crate::validate_network_host(host)?;
    if port == 0 {
        return Err(problem("invalid_network_port").into());
    }
    if username.is_empty()
        || username.len() > 256
        || username.trim() != username
        || username.chars().any(char::is_control)
    {
        return Err(problem("invalid_network_username").into());
    }
    crate::validate_email_address(from)?;
    if to.is_empty() || to.len() > crate::MAX_MAIL_RECIPIENTS {
        return Err(LocalizedMessage::new("network.recipients_invalid").into());
    }
    for rcpt in to {
        crate::validate_email_address(rcpt)?;
    }
    let expanded_subject = crate::Template::parse(subject)?
        .expand(context, crate::TemplateMode::Text)?
        .value;
    if expanded_subject.len() > crate::MAX_MAIL_SUBJECT_BYTES
        || expanded_subject.chars().any(char::is_control)
    {
        return Err(LocalizedMessage::new("network.mail_subject_invalid").into());
    }
    let expanded_body = crate::Template::parse(body)?
        .expand(context, crate::TemplateMode::Text)?
        .value;
    if expanded_body.len() > crate::MAX_MAIL_BODY_BYTES
        || expanded_body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(LocalizedMessage::new("network.mail_body_invalid").into());
    }
    Ok((expanded_subject, expanded_body))
}
