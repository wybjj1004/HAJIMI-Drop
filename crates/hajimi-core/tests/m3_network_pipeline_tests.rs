//! 修改点(S6-03): M3 强制加密网络动作（Upload / SendMail）端到端管线测试。
//! 覆盖：Planner 校验与 RemoteTarget、高危审批门禁、Executor 绑定读盘与账本提交、Undo 拒绝、Watcher Auto->Review 拦截、多步 Compress->Upload 链。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hajimi_core::{
    discover_targets_fixed_point,
    executor::{is_high_risk_step, Executor, M2Services, Selection},
    fs_ops::*,
    ledger::{ActionStatus, HistoryQuery, Ledger},
    model::*,
    planner::{
        ExecutionPlan, PlanInput, PlanOutput, PlanSource, Planner, SourceSnapshot, StepStatus,
    },
    undo::Undo,
    watcher::scheduler::{auto_action_allowed, observe_source_with_platform},
    LocalizedMessage, MailSendRequest, UploadFileRequest, Zeroizing,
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

fn norm_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

struct LocalFs {
    root: PathBuf,
    ids: Mutex<BTreeMap<String, Vec<u8>>>,
    receipts: Mutex<HashMap<String, Manifest>>,
}

impl LocalFs {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s6-m3-{tag}-{}-{}-{}",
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
        _: bool,
    ) -> Result<(), FsError> {
        if let Some(e) = new.entries.get(Path::new("")) {
            self.matches(from, e)
                .map_err(|_| fs_err(FsErrorKind::Verification, false))?;
        }
        if let Some(e) = old.entries.get(Path::new("")) {
            self.matches(to, e)
                .map_err(|_| fs_err(FsErrorKind::Conflict, false))?;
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

type UploadRecord = (UploadProtocol, String, String, Vec<u8>);
type MailRecord = (SmtpSecurity, String, String, String, Option<Vec<u8>>);

#[derive(Default)]
struct RecordingNetworkServices {
    secrets: BTreeMap<String, Vec<u8>>,
    uploads: Mutex<Vec<UploadRecord>>,
    mails: Mutex<Vec<MailRecord>>,
}

impl M2Services for RecordingNetworkServices {
    fn get_secret(&self, secret_ref: &str) -> Result<Option<Zeroizing<Vec<u8>>>, LocalizedMessage> {
        Ok(self.secrets.get(secret_ref).cloned().map(Zeroizing::new))
    }
    fn create_shortcut(
        &self,
        _: &Path,
        _: &Path,
        _: &str,
        _: &str,
        _: Option<&Path>,
        _: bool,
    ) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn render_shortcut_bytes(
        &self,
        _: &Path,
        _: &str,
        _: &str,
        _: Option<&Path>,
    ) -> Result<Vec<u8>, LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn write_clipboard_text(&self, _: &str) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn write_clipboard_files(&self, _: &[PathBuf]) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn change_properties(
        &self,
        _: &Path,
        _: Option<bool>,
        _: Option<bool>,
        _: Option<i64>,
    ) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn print_file(&self, _: &Path) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn open_with(&self, _: &Path, _: &[String], _: &Path) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
    fn upload_file(
        &self,
        request: &UploadFileRequest<'_>,
        reader: &mut dyn io::Read,
        _: &mut dyn OperationControl,
    ) -> Result<(), LocalizedMessage> {
        let mut buf = Vec::new();
        reader
            .read_to_end(&mut buf)
            .map_err(|_| LocalizedMessage::new("network.transfer_failed"))?;
        self.uploads.lock().unwrap().push((
            request.protocol,
            request.host.to_owned(),
            request.remote_path.to_owned(),
            buf,
        ));
        Ok(())
    }
    fn send_mail(
        &self,
        request: &MailSendRequest<'_>,
        attachment: Option<&mut dyn io::Read>,
        _: &mut dyn OperationControl,
    ) -> Result<(), LocalizedMessage> {
        let att = match attachment {
            Some(r) => {
                let mut buf = Vec::new();
                r.read_to_end(&mut buf)
                    .map_err(|_| LocalizedMessage::new("network.transfer_failed"))?;
                Some(buf)
            }
            None => None,
        };
        self.mails.lock().unwrap().push((
            request.security,
            request.host.to_owned(),
            request.subject.to_owned(),
            request.body.to_owned(),
            att,
        ));
        Ok(())
    }
}

fn plan_for(fs: &LocalFs, profile: Profile, rels: &[&str]) -> ExecutionPlan {
    let sources: Vec<PlanSource> = rels.iter().map(|r| fs.observe(r, &profile)).collect();
    let mut input = PlanInput {
        profile,
        sources,
        existing: Vec::new(),
    };
    discover_targets_fixed_point(&mut input, fs).unwrap();
    Planner::build_verified(&input, fs).unwrap()
}

fn make_profile(actions: Vec<ActionSpec>) -> Profile {
    let mut p = Profile::new("m3-net", "M3 Network");
    p.rules.push(Rule {
        id: "r1".into(),
        name: "Net rule".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::NameGlob {
            pattern: "*.txt".into(),
            case_sensitive: false,
        }],
        actions,
        continue_matching: false,
    });
    p
}

#[test]
fn sftp_upload_full_pipeline_requires_approval_records_remote_target_and_rejects_undo() -> TestResult
{
    let fs = LocalFs::new("sftp");
    fs.write("inbox/note.txt", b"hello-encrypted-sftp");
    let fp = "a".repeat(64);
    let upload_action = ActionSpec::Upload {
        protocol: UploadProtocol::Sftp,
        host: "nas.example.com".into(),
        port: 22,
        username: "backup".into(),
        remote_path: "/archive/{date:YYYY-MM}/{filename}".into(),
        secret_ref: "sftp-vault-1".into(),
        host_key_sha256: Some(fp),
        tls_cert_sha256: None,
        overwrite: false,
        on_error: OnError::Stop,
    };
    assert!(!auto_action_allowed(&upload_action));

    let profile = make_profile(vec![upload_action]);
    let plan = plan_for(&fs, profile, &["inbox/note.txt"]);
    assert_eq!(plan.chains.len(), 1);
    let chain = &plan.chains[0];
    assert!(!chain.default_selected);
    assert!(chain.risks.iter().any(|r| r.key == "risk.network_upload"));
    let step = &chain.steps[0];
    assert_eq!(step.status, StepStatus::Planned);
    assert!(step.to.is_none());
    assert!(is_high_risk_step(step));
    assert_eq!(
        step.output,
        PlanOutput::RemoteTarget("sftp://nas.example.com:22/archive/2023-11/note.txt".into())
    );

    let mut svc = RecordingNetworkServices::default();
    svc.secrets
        .insert("sftp-vault-1".into(), b"super-secret-pass".to_vec());
    let mut ledger = Ledger::open(fs.p("ledger.db"))?;

    // 未明确审批高危步骤时必须拒绝执行
    let mut control = NoCancellation;
    let denied = Executor::execute_with_services(
        &fs,
        Some(&svc),
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut control,
    )
    .expect_err("high risk upload must require approval");
    assert_eq!(denied.message.params["reason"], "approval_required");
    assert!(svc.uploads.lock().unwrap().is_empty());

    // 显式高危审批后执行成功并记录脱敏远程目标到账本
    let ok = Executor::execute_with_services(
        &fs,
        Some(&svc),
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut control,
    )?;
    assert_eq!(ok.results[0].status, ActionStatus::Succeeded);
    assert!(ok.results[0].committed);

    let uploads = svc.uploads.lock().unwrap();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, UploadProtocol::Sftp);
    assert_eq!(uploads[0].2, "/archive/2023-11/note.txt");
    assert_eq!(uploads[0].3, b"hello-encrypted-sftp");

    let rows = ledger.history(&HistoryQuery::default())?;
    let exec_row = rows
        .iter()
        .find(|r| r.data.status == ActionStatus::Succeeded)
        .expect("succeeded ledger row");
    assert_eq!(
        exec_row.data.target.as_deref(),
        Some("sftp://nas.example.com:22/archive/2023-11/note.txt")
    );

    // 远程上传不可应用内撤销
    let undo_report = Undo::record(
        &fs,
        &mut ledger,
        exec_row.id,
        1_700_000_030_000,
        1_700_000_031_000,
        &mut control,
    )?;
    assert_eq!(undo_report.results[0].status, ActionStatus::Skipped);
    assert_eq!(undo_report.results[0].message.key, "undo.not_supported");
    Ok(())
}

#[test]
fn send_mail_full_pipeline_expands_templates_attaches_source_and_blocks_auto_watch() -> TestResult {
    let fs = LocalFs::new("mail");
    fs.write("inbox/report.txt", b"quarterly-summary");
    let mail_action = ActionSpec::SendMail {
        security: SmtpSecurity::StartTls,
        host: "smtp.example.com".into(),
        port: 587,
        username: "bot@example.com".into(),
        from: "bot@example.com".into(),
        to: vec!["alice@example.com".into(), "bob@example.com".into()],
        subject: "Report: {filename} ({date:YYYY-MM-DD})".into(),
        body: "Attached file {filename} from {parent}.".into(),
        attach_source: true,
        secret_ref: "smtp-vault-1".into(),
        on_error: OnError::Stop,
    };
    assert!(!auto_action_allowed(&mail_action));

    let profile = make_profile(vec![mail_action]);
    let plan = plan_for(&fs, profile, &["inbox/report.txt"]);
    let chain = &plan.chains[0];
    assert!(!chain.default_selected);
    assert!(chain.risks.iter().any(|r| r.key == "risk.network_mail"));
    assert_eq!(
        chain.steps[0].output,
        PlanOutput::RemoteTarget(
            "smtp+starttls://smtp.example.com:587 -> alice@example.com (+1)".into()
        )
    );

    let mut svc = RecordingNetworkServices::default();
    svc.secrets
        .insert("smtp-vault-1".into(), b"smtp-app-password".to_vec());
    let mut ledger = Ledger::open(fs.p("ledger.db"))?;
    let mut control = NoCancellation;
    let res = Executor::execute_with_services(
        &fs,
        Some(&svc),
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut control,
    )?;
    assert_eq!(res.results[0].status, ActionStatus::Succeeded);
    let mails = svc.mails.lock().unwrap();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].0, SmtpSecurity::StartTls);
    assert_eq!(mails[0].2, "Report: report.txt (2023-11-14)");
    assert_eq!(mails[0].3, "Attached file report.txt from inbox.");
    assert_eq!(mails[0].4.as_deref(), Some(b"quarterly-summary".as_slice()));
    Ok(())
}

#[test]
fn planner_rejects_invalid_network_specs_and_chains_compress_into_upload() -> TestResult {
    let fs = LocalFs::new("validate");
    fs.write("inbox/data.txt", b"payload-for-zip");

    // 1. SFTP 缺少 host_key_sha256 在规划/校验期被拒绝
    let missing_fp = make_profile(vec![ActionSpec::Upload {
        protocol: UploadProtocol::Sftp,
        host: "nas.example.com".into(),
        port: 22,
        username: "u".into(),
        remote_path: "/out/{filename}".into(),
        secret_ref: "k1".into(),
        host_key_sha256: None,
        tls_cert_sha256: None,
        overwrite: false,
        on_error: OnError::Stop,
    }]);
    assert_eq!(
        Planner::validate_profile(&missing_fp)
            .expect_err("missing host key")
            .message
            .key,
        "network.host_key_required"
    );

    // 2. FTPS 填写了 SSH host_key_sha256 被拒绝
    let unexpected_fp = make_profile(vec![ActionSpec::Upload {
        protocol: UploadProtocol::FtpsExplicit,
        host: "ftp.example.com".into(),
        port: 21,
        username: "u".into(),
        remote_path: "/out/{filename}".into(),
        secret_ref: "k1".into(),
        host_key_sha256: Some("b".repeat(64)),
        tls_cert_sha256: None,
        overwrite: false,
        on_error: OnError::Stop,
    }]);
    assert_eq!(
        Planner::validate_profile(&unexpected_fp)
            .expect_err("ftps host key")
            .message
            .key,
        "network.host_key_unexpected"
    );

    // 修改点(Phase B1 测试): SFTP 填写 tls_cert_sha256 被拒绝；FTPS 填写合法 tls_cert_sha256 与 ~/ 相对路径均允许
    let sftp_with_tls = make_profile(vec![ActionSpec::Upload {
        protocol: UploadProtocol::Sftp,
        host: "nas.example.com".into(),
        port: 22,
        username: "u".into(),
        remote_path: "~/out/{filename}".into(),
        secret_ref: "k1".into(),
        host_key_sha256: Some("a".repeat(64)),
        tls_cert_sha256: Some("b".repeat(64)),
        overwrite: false,
        on_error: OnError::Stop,
    }]);
    assert_eq!(
        Planner::validate_profile(&sftp_with_tls)
            .expect_err("sftp tls cert")
            .message
            .key,
        "network.tls_cert_unexpected"
    );
    let ftps_pinned_home = make_profile(vec![ActionSpec::Upload {
        protocol: UploadProtocol::FtpsExplicit,
        host: "nas.example.com".into(),
        port: 21,
        username: "u".into(),
        remote_path: "~/out/{filename}".into(),
        secret_ref: "k1".into(),
        host_key_sha256: None,
        tls_cert_sha256: Some("c".repeat(64)),
        overwrite: false,
        on_error: OnError::Stop,
    }]);
    Planner::validate_profile(&ftps_pinned_home).expect("ftps pinned tls + home-relative path");
    // 修改点(A-P1-4 测试): 验证 FTPS 非法证书指纹返回专属键 network.tls_cert_invalid
    let ftps_bad_tls = make_profile(vec![ActionSpec::Upload {
        protocol: UploadProtocol::FtpsExplicit,
        host: "nas.example.com".into(),
        port: 21,
        username: "u".into(),
        remote_path: "/out/{filename}".into(),
        secret_ref: "k1".into(),
        host_key_sha256: None,
        tls_cert_sha256: Some("not-a-valid-fingerprint".into()),
        overwrite: false,
        on_error: OnError::Stop,
    }]);
    assert_eq!(
        Planner::validate_profile(&ftps_bad_tls)
            .expect_err("invalid ftps tls cert pin")
            .message
            .key,
        "network.tls_cert_invalid"
    );

    // 3. 禁连地址（127.0.0.1 / 169.254.169.254）在校验期直接拦截
    let blocked_host = make_profile(vec![ActionSpec::Upload {
        protocol: UploadProtocol::FtpsImplicit,
        host: "169.254.169.254".into(),
        port: 990,
        username: "u".into(),
        remote_path: "/out/{filename}".into(),
        secret_ref: "k1".into(),
        host_key_sha256: None,
        tls_cert_sha256: None,
        overwrite: false,
        on_error: OnError::Stop,
    }]);
    assert_eq!(
        Planner::validate_profile(&blocked_host)
            .expect_err("blocked host")
            .message
            .key,
        "network.host_blocked"
    );

    // 4. 多步链 Rename -> Upload：上传的是前序步骤重命名后的文件（验证链内 current 推进与绑定读盘）
    let chain_profile = make_profile(vec![
        ActionSpec::Rename {
            template: "staged-{name}.bin".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        },
        ActionSpec::Upload {
            protocol: UploadProtocol::FtpsExplicit,
            host: "nas.example.com".into(),
            port: 21,
            username: "u".into(),
            remote_path: "/zips/{filename}".into(),
            secret_ref: "ftp-key".into(),
            host_key_sha256: None,
            tls_cert_sha256: None,
            overwrite: true,
            on_error: OnError::Stop,
        },
    ]);
    let plan = plan_for(&fs, chain_profile, &["inbox/data.txt"]);
    assert_eq!(plan.chains[0].steps.len(), 2);
    assert_eq!(
        plan.chains[0].steps[1].output,
        PlanOutput::RemoteTarget("ftps://nas.example.com:21/zips/staged-data.bin".into())
    );
    let mut svc = RecordingNetworkServices::default();
    svc.secrets.insert("ftp-key".into(), b"ftp-pass".to_vec());
    let mut ledger = Ledger::open(fs.p("ledger.db"))?;
    let mut control = NoCancellation;
    let res = Executor::execute_with_services(
        &fs,
        Some(&svc),
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut control,
    )?;
    assert_eq!(res.results.len(), 2);
    assert!(res
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    let uploads = svc.uploads.lock().unwrap();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].2, "/zips/staged-data.bin");
    assert_eq!(uploads[0].3, b"payload-for-zip");
    Ok(())
}
