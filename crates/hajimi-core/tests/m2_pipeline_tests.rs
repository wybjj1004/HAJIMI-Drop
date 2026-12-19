#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    discover_targets_fixed_point,
    executor::{Executor, M2Services, Selection},
    fs_ops::*,
    ledger::{ActionStatus, HistoryQuery, Ledger},
    model::*,
    planner::{
        ExecutionPlan, PlanInput, PlanOutput, PlanSource, Planner, SourceSnapshot, StepStatus,
    },
    undo::Undo,
    watcher::scheduler::observe_source_with_platform,
    LocalizedMessage, Zeroizing,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
static NEXT: AtomicU64 = AtomicU64::new(0);

fn fs_err(kind: FsErrorKind, committed: bool) -> FsError {
    FsError {
        kind,
        committed,
        message: LocalizedMessage::new("fs.operation_failed"),
        cleanup_failures: Vec::new(),
    }
}

fn map_io(err: io::Error) -> FsErrorKind {
    match err.kind() {
        io::ErrorKind::AlreadyExists => FsErrorKind::Conflict,
        io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
        io::ErrorKind::Unsupported => FsErrorKind::Unsupported,
        io::ErrorKind::InvalidInput => FsErrorKind::InvalidPath,
        _ => FsErrorKind::Io,
    }
}

struct LocalFs {
    root: PathBuf,
    ids: Mutex<BTreeMap<String, Vec<u8>>>,
    receipts: Mutex<HashMap<String, Manifest>>,
    trashed: Mutex<Vec<PathBuf>>,
}

fn norm_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

impl LocalFs {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s5-05-{tag}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            ids: Mutex::new(BTreeMap::new()),
            receipts: Mutex::new(HashMap::new()),
            trashed: Mutex::new(Vec::new()),
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn s(&self, rel: &str) -> String {
        self.p(rel).to_string_lossy().replace('\\', "/")
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.p(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, bytes).unwrap();
        path
    }

    fn matches(&self, p: &Path, e: &Entry) -> io::Result<()> {
        let now = self.inspect(p)?;
        if now != e.metadata {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(hash) = e.sha256 {
            if <[u8; 32]>::from(Sha256::digest(fs::read(p)?)) != hash {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }

    fn move_id(&self, from: &Path, to: &Path) {
        let mut ids = self.ids.lock().unwrap();
        if let Some(id) = ids.remove(&norm_key(from)) {
            ids.insert(norm_key(to), id);
        }
    }

    fn record_receipt(&self, to: &Path, expected: &Manifest) -> io::Result<()> {
        let mut receipt = expected.clone();
        if let Some(root) = receipt.entries.get_mut(Path::new("")) {
            root.metadata = self.inspect(to)?;
        }
        self.receipts.lock().unwrap().insert(norm_key(to), receipt);
        Ok(())
    }

    fn observe(&self, rel: &str, profile: &Profile) -> PlanSource {
        let path = self.p(rel);
        let info = self.inspect(&path).unwrap();
        let meta = fs::symlink_metadata(&path).unwrap();
        let snapshot = SourceSnapshot {
            path: self.s(rel),
            size: info.size,
            mtime_nanos: info.modified.duration_since(UNIX_EPOCH).unwrap().as_nanos() as i128,
            is_dir: info.kind == NodeKind::Directory,
        };
        observe_source_with_platform(
            snapshot,
            &meta,
            profile,
            1_700_000_000_000,
            Some(false),
            self,
            None,
        )
        .unwrap()
    }
}

impl Drop for LocalFs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl FsPlatform for LocalFs {
    fn same_volume(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn bind_ancestors(&self, _: &[(PathBuf, Vec<u8>)]) -> io::Result<Box<dyn std::any::Any>> {
        Ok(Box::new(()))
    }

    fn take_publish_receipt(&self, target: &Path) -> Option<Manifest> {
        self.receipts.lock().unwrap().remove(&norm_key(target))
    }

    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let m = fs::symlink_metadata(path)?;
        let kind = if m.file_type().is_symlink() {
            NodeKind::Unsupported
        } else if m.is_file() {
            NodeKind::File
        } else if m.is_dir() {
            NodeKind::Directory
        } else {
            NodeKind::Unsupported
        };
        let mut ids = self.ids.lock().unwrap();
        let identity = ids
            .entry(norm_key(path))
            .or_insert_with(|| NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes().to_vec())
            .clone();
        Ok(NodeMetadata {
            identity,
            kind,
            size: if kind == NodeKind::File { m.len() } else { 0 },
            modified: m.modified()?,
            hidden: Some(false),
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for e in fs::read_dir(path)? {
            out.push(e?.path());
        }
        Ok(out)
    }

    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
        let now = self.inspect(path)?;
        if now != *expected || now.kind != NodeKind::File {
            return Err(io::ErrorKind::InvalidData.into());
        }
        File::open(path).map(Into::into)
    }

    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let meta = self.inspect(path)?;
        Ok((file.into(), meta))
    }

    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        fs::create_dir(path)?;
        self.inspect(path)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(from, e)?;
        }
        fs::rename(from, to)?;
        self.move_id(from, to);
        self.record_receipt(to, expected)?;
        Ok(())
    }

    fn replace_verified(
        &self,
        from: &Path,
        to: &Path,
        new: &Manifest,
        old: &Manifest,
        trash_old: bool,
    ) -> Result<(), FsError> {
        if let Some(e) = new.entries.get(Path::new("")) {
            self.matches(from, e)
                .map_err(|_| fs_err(FsErrorKind::Verification, false))?;
        }
        if let Some(e) = old.entries.get(Path::new("")) {
            self.matches(to, e)
                .map_err(|_| fs_err(FsErrorKind::Conflict, false))?;
        }
        if trash_old {
            self.trashed.lock().unwrap().push(to.to_owned());
        }
        fs::remove_file(to).map_err(|e| fs_err(map_io(e), false))?;
        fs::rename(from, to).map_err(|e| fs_err(map_io(e), true))?;
        self.move_id(from, to);
        self.record_receipt(to, new)
            .map_err(|e| fs_err(map_io(e), true))?;
        Ok(())
    }

    fn trash_verified(&self, path: &Path, _: &Path, expected: &Manifest) -> Result<(), FsError> {
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(path, e)
                .map_err(|_| fs_err(FsErrorKind::SourceChanged, false))?;
        }
        self.trashed.lock().unwrap().push(path.to_owned());
        fs::remove_file(path).map_err(|e| fs_err(map_io(e), false))?;
        self.ids.lock().unwrap().remove(&norm_key(path));
        Ok(())
    }

    fn delete_verified(&self, path: &Path, expected: &Manifest) -> io::Result<()> {
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(path, e)?;
        }
        fs::remove_file(path)?;
        self.ids.lock().unwrap().remove(&norm_key(path));
        Ok(())
    }

    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        self.matches(path, expected)?;
        fs::remove_file(path)?;
        self.ids.lock().unwrap().remove(&norm_key(path));
        Ok(())
    }

    fn remove_source_file_checked(
        &self,
        source: &Path,
        expected_source: &Entry,
        target: &Path,
        expected_target: &Entry,
    ) -> io::Result<()> {
        self.matches(source, expected_source)?;
        self.matches(target, expected_target)?;
        fs::remove_file(source)?;
        self.ids.lock().unwrap().remove(&norm_key(source));
        Ok(())
    }

    fn remove_empty_dir_checked(&self, path: &Path, _: &[u8]) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Ok(())
    }
}

type ShortcutCall = (PathBuf, PathBuf, String, String, bool);
type PropChangeCall = (PathBuf, Option<bool>, Option<bool>, Option<i64>);

#[derive(Default)]
struct TestM2Services {
    secrets: Mutex<BTreeMap<String, Vec<u8>>>,
    shortcuts: Mutex<Vec<ShortcutCall>>,
    clipboard_texts: Mutex<Vec<String>>,
    clipboard_files: Mutex<Vec<Vec<PathBuf>>>,
    prop_changes: Mutex<Vec<PropChangeCall>>,
    prints: Mutex<Vec<PathBuf>>,
    open_withs: Mutex<Vec<(PathBuf, Vec<String>, PathBuf)>>,
    mutate_mtime_on_props: bool,
    fail_shortcut: bool,
}

impl TestM2Services {
    fn set_secret(&self, key: &str, value: &[u8]) {
        self.secrets
            .lock()
            .unwrap()
            .insert(key.to_owned(), value.to_vec());
    }
}

impl M2Services for TestM2Services {
    fn get_secret(&self, secret_ref: &str) -> Result<Option<Zeroizing<Vec<u8>>>, LocalizedMessage> {
        Ok(self
            .secrets
            .lock()
            .unwrap()
            .get(secret_ref)
            .cloned()
            .map(Zeroizing::new))
    }

    fn create_shortcut(
        &self,
        target: &Path,
        link_path: &Path,
        arguments: &str,
        description: &str,
        _working_dir: Option<&Path>,
        overwrite: bool,
    ) -> Result<(), LocalizedMessage> {
        if !overwrite && link_path.exists() {
            return Err(LocalizedMessage::new("platform.operation_failed"));
        }
        fs::write(link_path, format!("LNK->{}", target.display()))
            .map_err(|_| LocalizedMessage::new("platform.operation_failed"))?;
        self.shortcuts.lock().unwrap().push((
            target.to_path_buf(),
            link_path.to_path_buf(),
            arguments.to_owned(),
            description.to_owned(),
            overwrite,
        ));
        Ok(())
    }

    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        _working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, LocalizedMessage> {
        if self.fail_shortcut {
            return Err(LocalizedMessage::new("platform.operation_failed"));
        }
        self.shortcuts.lock().unwrap().push((
            target.to_path_buf(),
            PathBuf::new(),
            arguments.to_owned(),
            description.to_owned(),
            false,
        ));
        Ok(format!("LNK->{}|{}|{}", target.display(), arguments, description).into_bytes())
    }

    fn write_clipboard_text(&self, text: &str) -> Result<(), LocalizedMessage> {
        self.clipboard_texts.lock().unwrap().push(text.to_owned());
        Ok(())
    }

    fn write_clipboard_files(&self, paths: &[PathBuf]) -> Result<(), LocalizedMessage> {
        self.clipboard_files.lock().unwrap().push(paths.to_vec());
        Ok(())
    }

    fn change_properties(
        &self,
        path: &Path,
        read_only: Option<bool>,
        hidden: Option<bool>,
        modified_unix_seconds: Option<i64>,
    ) -> Result<(), LocalizedMessage> {
        if self.mutate_mtime_on_props {
            if let Some(secs) = modified_unix_seconds {
                let target_time = UNIX_EPOCH + std::time::Duration::from_secs(secs as u64);
                let file = OpenOptions::new()
                    .write(true)
                    .open(path)
                    .map_err(|_| LocalizedMessage::new("platform.operation_failed"))?;
                file.set_modified(target_time)
                    .map_err(|_| LocalizedMessage::new("platform.operation_failed"))?;
            }
        }
        self.prop_changes.lock().unwrap().push((
            path.to_path_buf(),
            read_only,
            hidden,
            modified_unix_seconds,
        ));
        Ok(())
    }

    fn print_file(&self, path: &Path) -> Result<(), LocalizedMessage> {
        self.prints.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }

    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), LocalizedMessage> {
        self.open_withs.lock().unwrap().push((
            executable.to_path_buf(),
            arguments.to_vec(),
            target.to_path_buf(),
        ));
        Ok(())
    }
}

fn sel(selected_ids: Vec<usize>, approved_high_risk_ids: Vec<usize>) -> Selection {
    Selection {
        selected_ids,
        approved_high_risk_ids,
    }
}

fn single_rule_profile(id: &str, actions: Vec<ActionSpec>) -> Profile {
    let mut p = Profile::new(id, "M2 Test");
    p.rules.push(Rule {
        id: "r1".into(),
        name: "Rule 1".into(),
        enabled: true,
        target_kind: TargetKind::Both,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions,
        continue_matching: false,
    });
    p
}

fn build_plan(fx: &LocalFs, profile: Profile, rels: &[&str]) -> ExecutionPlan {
    let sources = rels.iter().map(|r| fx.observe(r, &profile)).collect();
    let mut input = PlanInput {
        profile,
        sources,
        existing: vec![],
    };
    discover_targets_fixed_point(&mut input, fx).unwrap();
    Planner::build_verified(&input, fx).unwrap()
}

fn make_id3v1_mp3(title: &str, artist: &str, album: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFB, 0x90, 0x00];
    bytes.extend_from_slice(&[0u8; 64]);
    let mut tag = [0u8; 128];
    tag[0..3].copy_from_slice(b"TAG");
    tag[3..3 + title.len()].copy_from_slice(title.as_bytes());
    tag[33..33 + artist.len()].copy_from_slice(artist.as_bytes());
    tag[63..63 + album.len()].copy_from_slice(album.as_bytes());
    bytes.extend_from_slice(&tag);
    bytes
}

#[test]
fn validate_profile_checks_m2_actions_and_blocks_unsafe_configs() {
    let bad_props = single_rule_profile(
        "p-props",
        vec![ActionSpec::ChangeProperties {
            read_only: None,
            hidden: None,
            modified_unix_seconds: None,
            on_error: OnError::Stop,
        }],
    );
    let err = Planner::validate_profile(&bad_props).unwrap_err();
    assert_eq!(err.message.params["reason"], "empty_properties_update");

    for bad_exe in [
        "",
        "relative.exe",
        r"\\server\share\viewer.exe",
        r"C:\Tools\script.bat",
        r"C:\Windows\System32\cmd.exe",
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        r"C:\Windows\System32\pwsh.exe",
    ] {
        let p = single_rule_profile(
            "p-exe",
            vec![ActionSpec::OpenWith {
                executable: bad_exe.into(),
                arguments: vec![],
                on_error: OnError::Stop,
            }],
        );
        let err = Planner::validate_profile(&p).unwrap_err();
        assert_eq!(
            err.message.params["reason"], "invalid_executable",
            "expected invalid_executable for {bad_exe}"
        );
    }

    let bad_args = single_rule_profile(
        "p-args",
        vec![ActionSpec::OpenWith {
            executable: r"C:\Program Files\App\viewer.exe".into(),
            arguments: vec!["--ok".into(), "line1\nline2".into()],
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_args)
            .unwrap_err()
            .message
            .params["reason"],
        "invalid_arguments"
    );

    let bad_lnk = single_rule_profile(
        "p-lnk",
        vec![ActionSpec::CreateShortcut {
            destination: r"C:\Links\{name}.txt".into(),
            arguments: String::new(),
            description: String::new(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_lnk)
            .unwrap_err()
            .message
            .params["reason"],
        "invalid_shortcut_extension"
    );

    let bad_split = single_rule_profile(
        "p-split",
        vec![ActionSpec::Split {
            destination_dir: r"C:\Out".into(),
            chunk_bytes: 512,
            delete_source: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_split)
            .unwrap_err()
            .message
            .params["reason"],
        "invalid_chunk_size"
    );

    let bad_secret = single_rule_profile(
        "p-sec",
        vec![ActionSpec::Encrypt {
            destination: r"C:\Out\{filename}.hjenc".into(),
            secret_ref: "bad/ref".into(),
            delete_source: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_secret)
            .unwrap_err()
            .message
            .key,
        "action.secret_ref_invalid"
    );
}

#[test]
fn planner_12_actions_outputs_conflicts_and_high_risk_gates() -> TestResult {
    let fx = LocalFs::new("planner");
    fx.write("a.txt", &vec![b'A'; 10_000]);
    fx.write("b.txt", b"hello-b");
    fx.write("evil.exe", b"MZ");
    fs::create_dir(fx.p("sub"))?;

    // 1. Split -> LocalMulti (3 parts + 1 manifest for 10,000 bytes @ 4096 chunk_bytes),
    // RenameNew on existing collision refused with split_rename_unsupported.
    let split_dir = fx.p("parts");
    fs::create_dir(&split_dir)?;
    let split_profile = single_rule_profile(
        "p-split",
        vec![ActionSpec::Split {
            destination_dir: split_dir.to_string_lossy().replace('\\', "/"),
            chunk_bytes: 4096,
            delete_source: true,
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
    );
    let plan = build_plan(&fx, split_profile.clone(), &["a.txt"]);
    assert!(!plan.chains[0].default_selected);
    assert!(plan.chains[0]
        .risks
        .iter()
        .any(|r| r.key == "risk.delete_source"));
    match &plan.chains[0].steps[0].output {
        PlanOutput::LocalMulti(paths) => {
            assert_eq!(paths.len(), 4);
            assert!(paths.iter().any(|p| p.ends_with("a.part0001")));
            assert!(paths.iter().any(|p| p.ends_with("a.part0003")));
            assert!(paths.iter().any(|p| p.ends_with("a.txt.hajimi.parts.json")));
        }
        other => panic!("expected LocalMulti, got {other:?}"),
    }

    // Occupy part0001 -> RenameNew must reject with split_rename_unsupported.
    fx.write("parts/a.part0001", b"collision");
    let mut input = PlanInput {
        profile: split_profile,
        sources: vec![fx.observe("a.txt", &single_rule_profile("p", vec![]))],
        existing: vec![],
    };
    let preview = discover_targets_fixed_point(&mut input, &fx)?;
    match &preview.chains[0].steps[0].status {
        StepStatus::Rejected(m) => assert_eq!(m.params["reason"], "split_rename_unsupported"),
        other => panic!("expected Rejected(split_rename_unsupported), got {other:?}"),
    }

    // 2. BatchAggregate sharing across multiple chains without false within_plan conflict,
    // including deterministic shared RenameNew when target exists on disk.
    fx.write("list.csv", b"old-csv");
    let list_profile = single_rule_profile(
        "p-list",
        vec![ActionSpec::CreateList {
            destination: fx.s("list.csv"),
            format: ListFormat::Csv,
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
    );
    let list_plan = build_plan(&fx, list_profile, &["a.txt", "b.txt"]);
    assert_eq!(list_plan.chains.len(), 2);
    let t0 = list_plan.chains[0].steps[0].to.as_deref().unwrap();
    let t1 = list_plan.chains[1].steps[0].to.as_deref().unwrap();
    assert_eq!(t0, t1);
    assert!(t0.ends_with("list (1).csv"));
    assert_eq!(
        list_plan.chains[0].steps[0].output,
        PlanOutput::BatchAggregate(t0.to_owned())
    );
    assert_eq!(
        list_plan.chains[1].steps[0].output,
        PlanOutput::BatchAggregate(t1.to_owned())
    );
    assert!(
        !list_plan.chains[0].steps[0]
            .conflict
            .as_ref()
            .unwrap()
            .within_plan
    );
    assert!(
        !list_plan.chains[1].steps[0]
            .conflict
            .as_ref()
            .unwrap()
            .within_plan
    );

    // 3. Join build_verified fails closed when manifest/parts are missing or invalid.
    let join_profile = single_rule_profile(
        "p-join",
        vec![ActionSpec::Join {
            destination: fx.s("joined.bin"),
            delete_parts: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let mut bad_join_input = PlanInput {
        profile: join_profile.clone(),
        sources: vec![fx.observe("b.txt", &join_profile)],
        existing: vec![],
    };
    discover_targets_fixed_point(&mut bad_join_input, &fx)?;
    let join_err = Planner::build_verified(&bad_join_input, &fx).unwrap_err();
    assert_eq!(join_err.message.params["reason"], "join_parts_invalid");

    // 4. Print rejects executable (.exe) and directory; marks safe text as high-risk SideEffectOnly.
    let print_profile = single_rule_profile(
        "p-print",
        vec![ActionSpec::Print {
            on_error: OnError::Stop,
        }],
    );
    let print_plan = build_plan(&fx, print_profile, &["b.txt", "evil.exe", "sub"]);
    assert_eq!(print_plan.chains[0].steps[0].status, StepStatus::Planned);
    assert_eq!(
        print_plan.chains[0].steps[0].output,
        PlanOutput::SideEffectOnly
    );
    assert!(!print_plan.chains[0].default_selected);
    assert!(print_plan.chains[0]
        .risks
        .iter()
        .any(|r| r.key == "risk.print_action"));
    match &print_plan.chains[1].steps[0].status {
        StepStatus::Rejected(m) => assert_eq!(m.params["reason"], "print_target_blocked"),
        other => panic!("expected print_target_blocked, got {other:?}"),
    }
    match &print_plan.chains[2].steps[0].status {
        StepStatus::Rejected(m) => assert_eq!(m.params["reason"], "regular_file_required"),
        other => panic!("expected regular_file_required, got {other:?}"),
    }

    // 5. OpenWith is marked high-risk (risk.external_script) and SideEffectOnly.
    let open_profile = single_rule_profile(
        "p-open",
        vec![ActionSpec::OpenWith {
            executable: r"C:\Program Files\Viewer\view.exe".into(),
            arguments: vec!["--read-only".into()],
            on_error: OnError::Stop,
        }],
    );
    let open_plan = build_plan(&fx, open_profile, &["b.txt"]);
    assert!(!open_plan.chains[0].default_selected);
    assert!(open_plan.chains[0]
        .risks
        .iter()
        .any(|r| r.key == "risk.external_script"));
    assert_eq!(
        open_plan.chains[0].steps[0].output,
        PlanOutput::SideEffectOnly
    );
    Ok(())
}

#[test]
fn executor_encrypt_decrypt_roundtrip_secret_missing_and_zero_secret_leak() -> TestResult {
    let fx = LocalFs::new("crypto");
    let plaintext = b"top-secret payload for XChaCha20-Poly1305 AEAD roundtrip!";
    fx.write("doc.txt", plaintext);
    let db_path = fx.p("history.sqlite");
    let mut ledger = Ledger::open(&db_path)?;
    let svc = TestM2Services::default();
    let passphrase = b"UltraSecret-Passphrase-987654321!";

    let enc_profile = single_rule_profile(
        "p-enc",
        vec![ActionSpec::Encrypt {
            destination: fx.s("doc.txt.hjenc"),
            secret_ref: "vault.main".into(),
            delete_source: true,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let enc_plan = build_plan(&fx, enc_profile.clone(), &["doc.txt"]);

    // High-risk delete_source: true must be blocked without explicit approval.
    let err = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &enc_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.message.params["reason"], "approval_required");

    // Missing secret returns crypto.secret_missing without deleting source or leaking ref.
    let missing_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &enc_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(missing_rep.results[0].status, ActionStatus::Failed);
    assert_eq!(missing_rep.results[0].message.key, "crypto.secret_missing");
    assert!(fx.p("doc.txt").exists());
    assert!(!fx.p("doc.txt.hjenc").exists());

    // Store secret -> encrypt succeeds and deletes source ONLY after commit.
    svc.set_secret("vault.main", passphrase);
    let enc_plan2 = build_plan(&fx, enc_profile, &["doc.txt"]);
    let enc_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &enc_plan2,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(enc_rep.results[0].status, ActionStatus::Succeeded);
    assert!(enc_rep.results[0].committed);
    assert!(!fx.p("doc.txt").exists());
    assert!(fx.p("doc.txt.hjenc").exists());

    // Wrong passphrase fails authentication cleanly and leaves ciphertext intact.
    svc.set_secret("vault.wrong", b"wrong-passphrase");
    let bad_dec_profile = single_rule_profile(
        "p-dec-bad",
        vec![ActionSpec::Decrypt {
            destination: fx.s("recovered.txt"),
            secret_ref: "vault.wrong".into(),
            delete_source: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let bad_dec_plan = build_plan(&fx, bad_dec_profile, &["doc.txt.hjenc"]);
    let bad_dec_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &bad_dec_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(bad_dec_rep.results[0].status, ActionStatus::Stale);
    assert_eq!(
        bad_dec_rep.results[0].message.key,
        "crypto.authentication_failed"
    );
    assert!(!fx.p("recovered.txt").exists());

    // Correct passphrase decrypts byte-for-byte.
    let dec_profile = single_rule_profile(
        "p-dec",
        vec![ActionSpec::Decrypt {
            destination: fx.s("recovered.txt"),
            secret_ref: "vault.main".into(),
            delete_source: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let dec_plan = build_plan(&fx, dec_profile, &["doc.txt.hjenc"]);
    let dec_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &dec_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(dec_rep.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(fx.p("recovered.txt"))?, plaintext);

    // Zero plaintext passphrase anywhere in serialized actions, plan debug, or SQLite ledger bytes!
    drop(ledger);
    let action_json = serde_json::to_string(&enc_plan2.chains[0].steps[0].action)?;
    assert!(!action_json.contains("UltraSecret-Passphrase-987654321!"));
    let plan_dbg = format!("{enc_plan2:?}");
    assert!(!plan_dbg.contains("UltraSecret-Passphrase-987654321!"));
    let db_bytes = fs::read(&db_path)?;
    assert!(
        !db_bytes.windows(passphrase.len()).any(|w| w == passphrase),
        "plaintext passphrase must never appear in SQLite ledger"
    );
    Ok(())
}

#[test]
fn executor_split_join_roundtrip_conflicts_and_delete_gates() -> TestResult {
    let fx = LocalFs::new("split-join");
    let mut payload = Vec::with_capacity(11_000);
    for i in 0..11_000u32 {
        payload.push((i % 251) as u8);
    }
    fx.write("big.bin", &payload);
    fs::create_dir(fx.p("out"))?;
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;

    // Seed partial collision at part0001 and verify TrashExisting replaces safely.
    fx.write("out/big.part0001", b"old-stale-part");
    let split_profile = single_rule_profile(
        "p-split",
        vec![ActionSpec::Split {
            destination_dir: fx.s("out"),
            chunk_bytes: 4096,
            delete_source: false,
            conflict_policy: ConflictPolicy::TrashExisting,
            on_error: OnError::Stop,
        }],
    );
    let split_plan = build_plan(&fx, split_profile, &["big.bin"]);
    let split_rep = Executor::execute(
        &fx,
        &mut ledger,
        &split_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(split_rep.results[0].status, ActionStatus::Succeeded);
    assert!(fx.p("out/big.part0001").exists());
    assert!(fx.p("out/big.part0002").exists());
    assert!(fx.p("out/big.part0003").exists());
    assert!(fx.p("out/big.bin.hajimi.parts.json").exists());
    assert_eq!(fx.trashed.lock().unwrap().len(), 1);

    // Join with delete_parts: true requires approval and cleans up all parts + manifest post-commit.
    let join_profile = single_rule_profile(
        "p-join",
        vec![ActionSpec::Join {
            destination: fx.s("rebuilt.bin"),
            delete_parts: true,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let join_plan = build_plan(&fx, join_profile, &["out/big.bin.hajimi.parts.json"]);
    assert!(Executor::execute(
        &fx,
        &mut ledger,
        &join_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation
    )
    .is_err());
    let join_rep = Executor::execute(
        &fx,
        &mut ledger,
        &join_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(join_rep.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(fx.p("rebuilt.bin"))?, payload);
    assert!(!fx.p("out/big.part0001").exists());
    assert!(!fx.p("out/big.bin.hajimi.parts.json").exists());
    Ok(())
}

#[test]
fn executor_system_actions_shortcut_clipboard_properties_print_open_with() -> TestResult {
    let fx = LocalFs::new("sys");
    fx.write("one.txt", b"one");
    fx.write("two.txt", b"two");
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;
    let svc = TestM2Services {
        mutate_mtime_on_props: true,
        ..Default::default()
    };

    // 1. CopyToClipboard multi-chain batch -> ONE OS clipboard call per mode.
    for (mode, expect_files) in [
        (ClipboardMode::Paths, false),
        (ClipboardMode::Names, false),
        (ClipboardMode::Files, true),
    ] {
        let p = single_rule_profile(
            "p-clip",
            vec![ActionSpec::CopyToClipboard {
                mode,
                on_error: OnError::Stop,
            }],
        );
        let plan = build_plan(&fx, p, &["one.txt", "two.txt"]);
        let rep = Executor::execute_with_services(
            &fx,
            Some(&svc),
            &mut ledger,
            &plan,
            &sel(vec![0, 1], vec![]),
            &mut NoCancellation,
        )?;
        assert_eq!(rep.results.len(), 2);
        assert!(rep
            .results
            .iter()
            .all(|r| r.status == ActionStatus::Succeeded));
        if expect_files {
            assert_eq!(svc.clipboard_files.lock().unwrap().len(), 1);
            assert_eq!(svc.clipboard_files.lock().unwrap()[0].len(), 2);
        }
    }
    let texts = svc.clipboard_texts.lock().unwrap().clone();
    assert_eq!(texts.len(), 2);
    assert_eq!(
        texts[0],
        format!("{}\n{}", fx.s("one.txt"), fx.s("two.txt"))
    );
    assert_eq!(texts[1], "one.txt\ntwo.txt");

    // 2. CreateShortcut with NoReplace and TrashExisting.
    let lnk_profile = single_rule_profile(
        "p-lnk",
        vec![ActionSpec::CreateShortcut {
            destination: fx.s("links/{name}.lnk"),
            arguments: "--open".into(),
            description: "Quick link".into(),
            conflict_policy: ConflictPolicy::TrashExisting,
            on_error: OnError::Stop,
        }],
    );
    fs::create_dir(fx.p("links"))?;
    fx.write("links/one.lnk", b"old-shortcut");
    let lnk_plan = build_plan(&fx, lnk_profile, &["one.txt"]);
    let lnk_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &lnk_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(lnk_rep.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fx.trashed.lock().unwrap().len(), 1);
    assert_eq!(svc.shortcuts.lock().unwrap().len(), 1);

    // 3. ChangeProperties chained with follow-up Move (verifies known manifest refresh).
    let prop_move_profile = single_rule_profile(
        "p-prop",
        vec![
            ActionSpec::ChangeProperties {
                read_only: Some(false),
                hidden: Some(true),
                modified_unix_seconds: Some(1_700_000_123),
                on_error: OnError::Stop,
            },
            ActionSpec::Move {
                destination: fx.s("moved_two.txt"),
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            },
        ],
    );
    let prop_plan = build_plan(&fx, prop_move_profile, &["two.txt"]);
    let prop_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &prop_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(prop_rep.results.len(), 2);
    assert!(prop_rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    assert!(fx.p("moved_two.txt").exists());
    assert!(!fx.p("two.txt").exists());

    // 4. Print & OpenWith require explicit approval, fail with service_unavailable when services=None,
    // and dispatch cleanly when approved + services provided.
    let print_open_profile = single_rule_profile(
        "p-po",
        vec![
            ActionSpec::Print {
                on_error: OnError::Stop,
            },
            ActionSpec::OpenWith {
                executable: r"C:\Program Files\Viewer\view.exe".into(),
                arguments: vec!["--flag".into()],
                on_error: OnError::Stop,
            },
        ],
    );
    let po_plan = build_plan(&fx, print_open_profile, &["one.txt"]);
    assert!(Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &po_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation
    )
    .is_err());

    let no_svc_rep = Executor::execute_with_services(
        &fx,
        None,
        &mut ledger,
        &po_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(no_svc_rep.results[0].status, ActionStatus::Failed);
    assert_eq!(
        no_svc_rep.results[0].message.key,
        "executor.service_unavailable"
    );

    let ok_po_rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &po_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(ok_po_rep.results.len(), 2);
    assert!(ok_po_rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    assert_eq!(svc.prints.lock().unwrap().len(), 1);
    assert_eq!(svc.open_withs.lock().unwrap().len(), 1);
    Ok(())
}

#[test]
fn executor_summary_actions_batch_aggregate_list_playlist_gallery() -> TestResult {
    let fx = LocalFs::new("summary-batch");
    fx.write("=formula.txt", b"hello");
    fx.write("normal.txt", b"world");
    fx.write("track1.mp3", &make_id3v1_mp3("Midnight", "Nujabes", "Luv"));
    fx.write("track2.mp3", b"no-id3-audio");
    fx.write("pic1.jpg", b"jpeg1");
    fx.write("pic2.png", b"png2");
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;

    // 1. CreateList (CSV) aggregating two chains into ONE atomic output with formula neutralization.
    let list_profile = single_rule_profile(
        "p-list",
        vec![ActionSpec::CreateList {
            destination: fx.s("inventory.csv"),
            format: ListFormat::Csv,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let list_plan = build_plan(&fx, list_profile, &["=formula.txt", "normal.txt"]);
    let list_rep = Executor::execute(
        &fx,
        &mut ledger,
        &list_plan,
        &sel(vec![0, 1], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(list_rep.results.len(), 2);
    assert!(list_rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded && r.committed));
    let csv = fs::read_to_string(fx.p("inventory.csv"))?;
    assert!(csv.contains("'=formula.txt,"));
    assert!(csv.contains("normal.txt,"));

    // 2. CreatePlaylist (M3U8) using lazily extracted ID3 tags from observe_source_with_platform.
    let pl_profile = single_rule_profile(
        "p-pl",
        vec![ActionSpec::CreatePlaylist {
            destination: fx.s("mix.m3u8"),
            format: PlaylistFormat::M3u8,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let pl_plan = build_plan(&fx, pl_profile, &["track1.mp3", "track2.mp3"]);
    let pl_rep = Executor::execute(
        &fx,
        &mut ledger,
        &pl_plan,
        &sel(vec![0, 1], vec![]),
        &mut NoCancellation,
    )?;
    assert!(pl_rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    let m3u = fs::read_to_string(fx.p("mix.m3u8"))?;
    assert!(m3u.starts_with("#EXTM3U\n"));
    assert!(m3u.contains("#EXTINF:-1,Nujabes - Midnight\n"));
    assert!(m3u.contains("#EXTINF:-1,track2.mp3\n"));

    // 3. CreateGallery (offline static HTML5) aggregating two images.
    let gal_profile = single_rule_profile(
        "p-gal",
        vec![ActionSpec::CreateGallery {
            destination: fx.s("gallery.html"),
            title: "My <Safe> Photos".into(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let gal_plan = build_plan(&fx, gal_profile, &["pic1.jpg", "pic2.png"]);
    let gal_rep = Executor::execute(
        &fx,
        &mut ledger,
        &gal_plan,
        &sel(vec![0, 1], vec![]),
        &mut NoCancellation,
    )?;
    assert!(gal_rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    let html = fs::read_to_string(fx.p("gallery.html"))?;
    assert!(html.contains("My &lt;Safe&gt; Photos"));
    assert!(html.contains("src=\"pic1.jpg\""));
    assert!(html.contains("src=\"pic2.png\""));
    assert!(!html.to_ascii_lowercase().contains("<script"));
    Ok(())
}

#[test]
fn undo_refuses_all_12_m2_actions_with_not_supported_and_no_fs_mutation() -> TestResult {
    let fx = LocalFs::new("undo-m2");
    fx.write("src.txt", &vec![b'X'; 5000]);
    fs::create_dir(fx.p("split_out"))?;
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;
    let svc = TestM2Services::default();
    svc.set_secret("k1", b"passphrase-for-undo-test");

    // 1. Encrypt
    let enc_plan = build_plan(
        &fx,
        single_rule_profile(
            "u-enc",
            vec![ActionSpec::Encrypt {
                destination: fx.s("src.hjenc"),
                secret_ref: "k1".into(),
                delete_source: false,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
        ),
        &["src.txt"],
    );
    let r_enc = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &enc_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;

    // 2. Decrypt
    let dec_plan = build_plan(
        &fx,
        single_rule_profile(
            "u-dec",
            vec![ActionSpec::Decrypt {
                destination: fx.s("dec.txt"),
                secret_ref: "k1".into(),
                delete_source: false,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
        ),
        &["src.hjenc"],
    );
    let r_dec = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &dec_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;

    // 3. Split
    let split_plan = build_plan(
        &fx,
        single_rule_profile(
            "u-split",
            vec![ActionSpec::Split {
                destination_dir: fx.s("split_out"),
                chunk_bytes: 4096,
                delete_source: false,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
        ),
        &["src.txt"],
    );
    let r_split = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &split_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;

    // 4. Join
    let join_plan = build_plan(
        &fx,
        single_rule_profile(
            "u-join",
            vec![ActionSpec::Join {
                destination: fx.s("joined.txt"),
                delete_parts: false,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
        ),
        &["split_out/src.txt.hajimi.parts.json"],
    );
    let r_join = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &join_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;

    // 5..12: CreateShortcut, CopyToClipboard, ChangeProperties, Print, OpenWith,
    // CreateList, CreatePlaylist, CreateGallery
    let rest_actions = vec![
        ActionSpec::CreateShortcut {
            destination: fx.s("s.lnk"),
            arguments: String::new(),
            description: String::new(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
        ActionSpec::CopyToClipboard {
            mode: ClipboardMode::Paths,
            on_error: OnError::Stop,
        },
        ActionSpec::ChangeProperties {
            read_only: Some(false),
            hidden: None,
            modified_unix_seconds: None,
            on_error: OnError::Stop,
        },
        ActionSpec::Print {
            on_error: OnError::Stop,
        },
        ActionSpec::OpenWith {
            executable: r"C:\Program Files\Viewer\view.exe".into(),
            arguments: vec![],
            on_error: OnError::Stop,
        },
        ActionSpec::CreateList {
            destination: fx.s("l.txt"),
            format: ListFormat::Txt,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
        ActionSpec::CreatePlaylist {
            destination: fx.s("p.m3u8"),
            format: PlaylistFormat::M3u8,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
        ActionSpec::CreateGallery {
            destination: fx.s("g.html"),
            title: "G".into(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
    ];
    let mut run_ids = vec![r_enc.run_id, r_dec.run_id, r_split.run_id, r_join.run_id];
    for (idx, act) in rest_actions.into_iter().enumerate() {
        let plan = build_plan(
            &fx,
            single_rule_profile(&format!("u-{idx}"), vec![act]),
            &["src.txt"],
        );
        let rep = Executor::execute_with_services(
            &fx,
            Some(&svc),
            &mut ledger,
            &plan,
            &sel(vec![0], vec![0]),
            &mut NoCancellation,
        )?;
        assert_eq!(rep.results[0].status, ActionStatus::Succeeded);
        run_ids.push(rep.run_id);
    }

    assert_eq!(run_ids.len(), 12);
    for run_id in run_ids {
        let records = ledger.history(&HistoryQuery {
            run_id: Some(run_id),
            ..Default::default()
        })?;
        let terminal = records
            .iter()
            .find(|r| r.data.status == ActionStatus::Succeeded)
            .unwrap();
        let undo_rep = Undo::record(
            &fx,
            &mut ledger,
            terminal.id,
            1_700_000_001_000,
            1_700_000_002_000,
            &mut NoCancellation,
        )?;
        assert_eq!(undo_rep.results.len(), 1);
        assert_eq!(undo_rep.results[0].status, ActionStatus::Skipped);
        assert_eq!(
            undo_rep.results[0].message.key, "undo.not_supported",
            "expected undo.not_supported for {:?}",
            terminal.data.action
        );
    }

    // All generated files remain untouched on disk after undo attempts.
    assert!(fx.p("src.hjenc").exists());
    assert!(fx.p("dec.txt").exists());
    assert!(fx.p("joined.txt").exists());
    assert!(fx.p("s.lnk").exists());
    assert!(fx.p("l.txt").exists());
    assert!(fx.p("p.m3u8").exists());
    assert!(fx.p("g.html").exists());
    Ok(())
}

#[test]
fn s5_r3_p0_3_join_rejects_virtualized_collisions_and_stale_part_drift() -> TestResult {
    let fx = LocalFs::new("s5-r3-join");
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;

    // 1. Join after a virtualizing Move step (via continue_matching) is rejected in Planner.
    let part1 = fx.write("virt.part0001", b"AAAA");
    let _part2 = fx.write("virt.part0002", b"BBBB");
    let mut r_move = Rule {
        id: "r-move".into(),
        name: "MoveFirst".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Move {
            destination: fx.s("moved/{filename}"),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
        continue_matching: true,
    };
    let r_join = Rule {
        id: "r-join".into(),
        name: "JoinAfterMove".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Join {
            destination: fx.s("out/joined.bin"),
            delete_parts: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    };
    let mut p_virt = Profile::new("p-virt", "Virtualized Join");
    p_virt.rules = vec![r_move.clone(), r_join.clone()];
    let virt_plan = Planner::build_plan(&PlanInput {
        profile: p_virt,
        sources: vec![fx.observe("virt.part0001", &Profile::new("p-virt", "V"))],
        existing: vec![],
    })?;
    assert_eq!(virt_plan.chains[0].steps.len(), 2);
    assert!(matches!(
        &virt_plan.chains[0].steps[1].status,
        StepStatus::Rejected(msg) if msg.params.get("reason").and_then(|v| v.as_str()) == Some("join_parts_invalid")
    ));
    let _ = (&part1, &mut r_move);

    // 2. Join { delete_parts: true } whose discovered part2 is another chain's source is rejected.
    fx.write("col.part0001", b"1111");
    fx.write("col.part0002", b"2222");
    fs::create_dir_all(fx.p("out"))?;
    let mut p_col = Profile::new("p-col", "Join Source Collision");
    p_col.rules = vec![
        Rule {
            id: "r-j".into(),
            name: "JoinPart1".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![Condition::NameGlob {
                pattern: "*.part0001".into(),
                case_sensitive: false,
            }],
            actions: vec![ActionSpec::Join {
                destination: fx.s("out/col.bin"),
                delete_parts: true,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
            continue_matching: false,
        },
        Rule {
            id: "r-c".into(),
            name: "CopyPart2".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![Condition::NameGlob {
                pattern: "*.part0002".into(),
                case_sensitive: false,
            }],
            actions: vec![ActionSpec::Copy {
                destination: fx.s("out/col_copy.bin"),
                conflict_policy: ConflictPolicy::Skip,
                continue_with: ContinueWith::Original,
                on_error: OnError::Stop,
            }],
            continue_matching: false,
        },
    ];
    let mut col_input = PlanInput {
        sources: vec![
            fx.observe("col.part0001", &p_col),
            fx.observe("col.part0002", &p_col),
        ],
        profile: p_col,
        existing: vec![],
    };
    discover_targets_fixed_point(&mut col_input, &fx)?;
    let col_err = Planner::build_verified(&col_input, &fx).unwrap_err();
    assert_eq!(
        col_err
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("protected_source")
    );

    // 3. Join whose planned target collides with its own discovered part0002 is rejected.
    let p_self_target = single_rule_profile(
        "p-self-target",
        vec![ActionSpec::Join {
            destination: fx.s("col.part0002"),
            delete_parts: false,
            conflict_policy: ConflictPolicy::Overwrite,
            on_error: OnError::Stop,
        }],
    );
    let mut self_input = PlanInput {
        sources: vec![fx.observe("col.part0001", &p_self_target)],
        profile: p_self_target,
        existing: vec![],
    };
    discover_targets_fixed_point(&mut self_input, &fx)?;
    let self_err = Planner::build_verified(&self_input, &fx).unwrap_err();
    assert_eq!(
        self_err
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("source_target_overlap")
    );

    // 4. Manifestless .part0001: mutating .part0002 between build_verified and execute -> Stale.
    fx.write("drift.part0001", b"PART1");
    fx.write("drift.part0002", b"PART2");
    let p_drift = single_rule_profile(
        "p-drift",
        vec![ActionSpec::Join {
            destination: fx.s("out/drift.bin"),
            delete_parts: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    let drift_plan = build_plan(&fx, p_drift.clone(), &["drift.part0001"]);
    assert!(drift_plan
        .extra_consumed_paths()
        .iter()
        .any(|p| p.ends_with("drift.part0002")));
    // Mutate part0002 bytes after preview freeze.
    fx.write("drift.part0002", b"TAMPERED");
    let drift_rep = Executor::execute(
        &fx,
        &mut ledger,
        &drift_plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(drift_rep.results[0].status, ActionStatus::Stale);
    assert!(!fx.p("out/drift.bin").exists());

    // 5. Adding .part0003 after build_verified -> Stale.
    let drift_plan2 = build_plan(&fx, p_drift.clone(), &["drift.part0001"]);
    fx.write("drift.part0003", b"EXTRA");
    let drift_rep2 = Executor::execute(
        &fx,
        &mut ledger,
        &drift_plan2,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(drift_rep2.results[0].status, ActionStatus::Stale);
    assert!(!fx.p("out/drift.bin").exists());

    // 6. Removing .part0003 after build_verified -> Stale.
    let drift_plan3 = build_plan(&fx, p_drift, &["drift.part0001"]);
    fs::remove_file(fx.p("drift.part0003"))?;
    let drift_rep3 = Executor::execute(
        &fx,
        &mut ledger,
        &drift_plan3,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(drift_rep3.results[0].status, ActionStatus::Stale);
    assert!(!fx.p("out/drift.bin").exists());
    Ok(())
}

#[test]
fn s5_r3_p1_4_create_shortcut_atomic_staging_failure_preserves_existing_and_records_receipts(
) -> TestResult {
    let fx = LocalFs::new("s5-r3-lnk");
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;
    fx.write("doc.txt", b"payload");
    fs::create_dir_all(fx.p("links"))?;
    let lnk_path = fx.write("links/doc.lnk", b"EXISTING-LNK-CONTENT");

    let lnk_profile = single_rule_profile(
        "p-lnk-fail",
        vec![ActionSpec::CreateShortcut {
            destination: fx.s("links/doc.lnk"),
            arguments: "--open".into(),
            description: "Atomic shortcut".into(),
            conflict_policy: ConflictPolicy::TrashExisting,
            on_error: OnError::Stop,
        }],
    );

    // 1. Failing render_shortcut_bytes under TrashExisting must NOT trash existing .lnk.
    let failing_svc = TestM2Services {
        fail_shortcut: true,
        ..Default::default()
    };
    let fail_plan = build_plan(&fx, lnk_profile.clone(), &["doc.txt"]);
    let fail_rep = Executor::execute_with_services(
        &fx,
        Some(&failing_svc),
        &mut ledger,
        &fail_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(fail_rep.results[0].status, ActionStatus::Failed);
    assert!(!fail_rep.results[0].committed);
    assert!(fx.trashed.lock().unwrap().is_empty());
    assert_eq!(fs::read(&lnk_path)?, b"EXISTING-LNK-CONTENT");

    // 2. Successful CreateShortcut populates verification receipt and ledger watch_receipts.
    let ok_svc = TestM2Services::default();
    let ok_plan = build_plan(&fx, lnk_profile, &["doc.txt"]);
    let ok_rep = Executor::execute_with_services(
        &fx,
        Some(&ok_svc),
        &mut ledger,
        &ok_plan,
        &sel(vec![0], vec![0]),
        &mut NoCancellation,
    )?;
    assert_eq!(ok_rep.results[0].status, ActionStatus::Succeeded);
    assert!(ok_rep.results[0].committed);
    let receipt = ok_rep.results[0]
        .verification
        .as_ref()
        .expect("CreateShortcut must capture publish receipt");
    let root_entry = &receipt.entries[Path::new("")];
    let fp = hajimi_core::ledger::ContentFingerprint {
        size: root_entry.metadata.size,
        mtime_nanos: root_entry
            .metadata
            .modified
            .duration_since(UNIX_EPOCH)?
            .as_nanos() as i128,
        sha256: root_entry.sha256,
    };
    assert!(ledger.is_watch_suppressed(&lnk_path, &fp)?);
    assert_eq!(fx.trashed.lock().unwrap().len(), 1);
    assert!(fs::read_to_string(&lnk_path)?.starts_with("LNK->"));
    Ok(())
}

#[test]
fn s5_r3_p1_7_unequal_depth_aggregate_coalesces_and_same_chain_duplicate_is_detected() -> TestResult
{
    let fx = LocalFs::new("s5-r3-batch");
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;
    let svc = TestM2Services::default();
    fx.write("alpha.txt", b"a");
    fx.write("beta.txt", b"b");

    // 1. Unequal-depth chains: alpha matches [CopyToClipboard, CreateList], beta matches [CreateList].
    let mut p_unequal = Profile::new("p-unequal", "Unequal Depth Batch");
    p_unequal.rules = vec![
        Rule {
            id: "r-clip-alpha".into(),
            name: "ClipAlpha".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![Condition::NameGlob {
                pattern: "alpha.txt".into(),
                case_sensitive: false,
            }],
            actions: vec![ActionSpec::CopyToClipboard {
                mode: ClipboardMode::Names,
                on_error: OnError::Stop,
            }],
            continue_matching: true,
        },
        Rule {
            id: "r-list-all".into(),
            name: "ListAll".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![ActionSpec::CreateList {
                destination: fx.s("out.csv"),
                format: ListFormat::Csv,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
            continue_matching: false,
        },
    ];
    let unequal_plan = build_plan(&fx, p_unequal, &["alpha.txt", "beta.txt"]);
    let rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &unequal_plan,
        &sel(vec![0, 1], vec![]),
        &mut NoCancellation,
    )?;
    assert!(!rep.uncertain);
    assert!(rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    let csv = fs::read_to_string(fx.p("out.csv"))?;
    assert!(csv.contains("alpha.txt"));
    assert!(csv.contains("beta.txt"));
    assert_eq!(csv.lines().count(), 3); // header + 2 rows in one single CSV

    // 2. Same-chain duplicate CreateList via continue_matching is detected in Planner.
    for (policy, expect_rejected) in [
        (ConflictPolicy::Skip, false),
        (ConflictPolicy::Overwrite, true),
        (ConflictPolicy::RenameNew, false),
    ] {
        let mut p_dup = Profile::new("p-dup", "Same Chain Duplicate Aggregate");
        p_dup.rules = vec![
            Rule {
                id: "r-1".into(),
                name: "First".into(),
                enabled: true,
                target_kind: TargetKind::File,
                filter_mode: FilterMode::All,
                conditions: vec![],
                actions: vec![ActionSpec::CreateList {
                    destination: fx.s("dup.csv"),
                    format: ListFormat::Csv,
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                }],
                continue_matching: true,
            },
            Rule {
                id: "r-2".into(),
                name: "Second".into(),
                enabled: true,
                target_kind: TargetKind::File,
                filter_mode: FilterMode::All,
                conditions: vec![],
                actions: vec![ActionSpec::CreateList {
                    destination: fx.s("dup.csv"),
                    format: ListFormat::Csv,
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                }],
                continue_matching: false,
            },
        ];
        let plan = Planner::build_plan(&PlanInput {
            sources: vec![fx.observe("alpha.txt", &p_dup)],
            profile: p_dup,
            existing: vec![],
        })?;
        let step1 = &plan.chains[0].steps[1];
        if expect_rejected {
            assert!(matches!(
                &step1.status,
                StepStatus::Rejected(msg) if msg.params.get("reason").and_then(|v| v.as_str()) == Some("planned_target_protected")
            ));
        } else {
            let conflict = step1
                .conflict
                .as_ref()
                .expect("duplicate same-chain aggregate must record conflict");
            assert!(conflict.within_plan);
            if policy == ConflictPolicy::Skip {
                assert_eq!(step1.status, StepStatus::Skipped);
            } else {
                assert_eq!(step1.status, StepStatus::Planned);
                assert_ne!(step1.to, plan.chains[0].steps[0].to);
            }
        }
    }
    Ok(())
}

#[test]
fn s5_r3_p1_9_change_properties_suppresses_new_mtime_and_virtualizes_followup_rules() -> TestResult
{
    let fx = LocalFs::new("s5-r3-props");
    let mut ledger = Ledger::open(fx.p("history.sqlite"))?;
    let svc = TestM2Services {
        mutate_mtime_on_props: true,
        ..Default::default()
    };
    let doc = fx.write("doc.txt", b"property-target");
    let old_meta = fx.inspect(&doc)?;
    let old_nanos = old_meta.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128;
    let new_unix_secs: i64 = 1_700_000_555;
    let new_nanos: i128 = i128::from(new_unix_secs) * 1_000_000_000;
    assert_ne!(old_nanos, new_nanos);

    let prop_profile = single_rule_profile(
        "p-props-mtime",
        vec![ActionSpec::ChangeProperties {
            read_only: None,
            hidden: None,
            modified_unix_seconds: Some(new_unix_secs),
            on_error: OnError::Stop,
        }],
    );
    let plan = build_plan(&fx, prop_profile, &["doc.txt"]);
    let rep = Executor::execute_with_services(
        &fx,
        Some(&svc),
        &mut ledger,
        &plan,
        &sel(vec![0], vec![]),
        &mut NoCancellation,
    )?;
    assert_eq!(rep.results[0].status, ActionStatus::Succeeded);

    let new_meta = fx.inspect(&doc)?;
    let actual_new_nanos = new_meta.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128;
    let sha: [u8; 32] = Sha256::digest(b"property-target").into();
    let new_fp = hajimi_core::ledger::ContentFingerprint {
        size: new_meta.size,
        mtime_nanos: actual_new_nanos,
        sha256: Some(sha),
    };
    let unrelated_fp = hajimi_core::ledger::ContentFingerprint {
        size: new_meta.size,
        mtime_nanos: actual_new_nanos + 5_000_000_000,
        sha256: Some(sha),
    };
    // New mtime is suppressed in watch_receipts; unrelated future mtime is NOT suppressed.
    assert!(ledger.is_watch_suppressed(&doc, &new_fp)?);
    assert!(!ledger.is_watch_suppressed(&doc, &unrelated_fp)?);

    // Planner virtualizes follow-up continue_matching rules after ChangeProperties so stale
    // pre-mutation read_only/hidden/modified conditions cannot falsely match.
    let mut p_virt = Profile::new("p-props-virt", "Props Virtualize");
    p_virt.rules = vec![
        Rule {
            id: "r-props".into(),
            name: "Props".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![ActionSpec::ChangeProperties {
                read_only: Some(false),
                hidden: Some(false),
                modified_unix_seconds: Some(1_700_000_999),
                on_error: OnError::Stop,
            }],
            continue_matching: true,
        },
        Rule {
            id: "r-stale-attr".into(),
            name: "StaleAttr".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![Condition::Attribute {
                attribute: FileAttribute::ReadOnly,
                value: true,
            }],
            actions: vec![ActionSpec::Rename {
                template: "should_not_match.txt".into(),
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
            continue_matching: true,
        },
        Rule {
            id: "r-stale-date".into(),
            name: "StaleDate".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![Condition::Date {
                field: DateField::Modified,
                comparison: Comparison::Greater,
                unix_seconds: 1_000_000_000,
            }],
            actions: vec![ActionSpec::Rename {
                template: "should_not_match_date.txt".into(),
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
            continue_matching: false,
        },
    ];
    let mut src = fx.observe("doc.txt", &p_virt);
    src.read_only = Some(true);
    let virt_plan = Planner::build_plan(&PlanInput {
        profile: p_virt,
        sources: vec![src],
        existing: vec![],
    })?;
    assert_eq!(virt_plan.chains[0].steps.len(), 1);
    Ok(())
}

#[test]
fn s5_r3_p2_validate_profile_bounds_filetime_controls_and_utf16_limits() {
    // 1. Out-of-range modified_unix_seconds rejected by validate_profile (and exact bounds accepted).
    for bad_secs in [i64::MIN, -11_644_473_600, 910_692_730_086, i64::MAX] {
        let p = single_rule_profile(
            "p-bad-time",
            vec![ActionSpec::ChangeProperties {
                read_only: None,
                hidden: None,
                modified_unix_seconds: Some(bad_secs),
                on_error: OnError::Stop,
            }],
        );
        let err = Planner::validate_profile(&p).unwrap_err();
        assert_eq!(
            err.message.params.get("reason").and_then(|v| v.as_str()),
            Some("mtime_range"),
            "expected mtime_range for {bad_secs}"
        );
    }
    for ok_secs in [-11_644_473_599, 0, 910_692_730_085] {
        let p = single_rule_profile(
            "p-ok-time",
            vec![ActionSpec::ChangeProperties {
                read_only: None,
                hidden: None,
                modified_unix_seconds: Some(ok_secs),
                on_error: OnError::Stop,
            }],
        );
        Planner::validate_profile(&p).unwrap();
    }

    // 2. ASCII control chars and oversized UTF-16 rejected in OpenWith and CreateShortcut.
    let bad_open_ctrl = single_rule_profile(
        "p-ow-ctrl",
        vec![ActionSpec::OpenWith {
            executable: "C:/Tools/viewer.exe".into(),
            arguments: vec!["--flag\tbad".into()],
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_open_ctrl)
            .unwrap_err()
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("invalid_arguments")
    );

    let bad_open_len = single_rule_profile(
        "p-ow-len",
        vec![ActionSpec::OpenWith {
            executable: "C:/Tools/viewer.exe".into(),
            arguments: vec!["a".repeat(33_000)],
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_open_len)
            .unwrap_err()
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("invalid_arguments")
    );

    // Blocked LOLBin in OpenWith (from unified 36-entry list).
    let bad_lolbin = single_rule_profile(
        "p-ow-lolbin",
        vec![ActionSpec::OpenWith {
            executable: "C:/Windows/System32/certutil.exe".into(),
            arguments: vec![],
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_lolbin)
            .unwrap_err()
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("invalid_executable")
    );

    let bad_lnk_ctrl = single_rule_profile(
        "p-lnk-ctrl",
        vec![ActionSpec::CreateShortcut {
            destination: "C:/Links/{name}.lnk".into(),
            arguments: "ok".into(),
            description: "desc\x07bell".into(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_lnk_ctrl)
            .unwrap_err()
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("invalid_arguments")
    );

    let bad_lnk_len = single_rule_profile(
        "p-lnk-len",
        vec![ActionSpec::CreateShortcut {
            destination: "C:/Links/{name}.lnk".into(),
            arguments: "x".repeat(32_000),
            description: String::new(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
    );
    assert_eq!(
        Planner::validate_profile(&bad_lnk_len)
            .unwrap_err()
            .message
            .params
            .get("reason")
            .and_then(|v| v.as_str()),
        Some("invalid_arguments")
    );
}
