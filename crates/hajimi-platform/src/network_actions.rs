//! 修改点(S6-02): 强制加密网络传输实现（SFTP / FTPS Explicit & Implicit / SMTPS / STARTTLS）。
//!
//! 安全不变量：
//! - 绝不提供明文 FTP 或明文 SMTP，绝不提供跳过 TLS 证书或 SSH 主机指纹校验的开关；
//! - SFTP 握手在发送任何认证载荷前以常量时间校验 `host_key_sha256`，临时单线程 tokio runtime 用完即释放（托盘 0 MB 常驻开销）；
//! - FTPS 强制 `AUTH TLS`/`PBSZ 0`/`PROT P`，且 PASV/EPSV 数据通道强制锁定已验控制通道 IP（防 FTP Bounce SSRF）；
//! - SMTP 仅使用 `Tls::Wrapper` (SMTPS) 或 `Tls::Required` (STARTTLS)，拨号前 DNS 预解析并锁定已验 IP，TLS SNI 保持原 `host`（防 DNS 重绑定与 SSRF）；
//! - 所有凭据以 `Zeroizing` 托管，所有错误仅输出脱敏结构化 `LocalizedMessage`。

use crate::{MailSendProvider, NetworkUploadProvider};
use hajimi_core::{
    is_blocked_network_ip, normalize_remote_path, validate_email_address, validate_network_host,
    LocalizedMessage, MailSendRequest, OperationControl, SmtpSecurity, UploadFileRequest,
    UploadProtocol, Zeroizing, MAX_MAIL_ATTACHMENT_BYTES, MAX_MAIL_BODY_BYTES, MAX_MAIL_RECIPIENTS,
    MAX_MAIL_SUBJECT_BYTES, MAX_UPLOAD_BYTES,
};
use lettre::message::{header::ContentType, Attachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{Message, SmtpTransport, Transport};
use russh::client::Handler;
use russh::keys::{decode_secret_key, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream, Status};
use tokio::io::AsyncWriteExt;

/// TCP 连接超时（15 秒）。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 单次网络读写超时（30 秒）。
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次上传/发信总预算超时（120 秒）。
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
/// 流式分块大小（32 KiB，与 SFTP 单包写上限对齐）。
const STREAM_CHUNK_BYTES: usize = 32 * 1024;

/// 无状态加密网络传输执行器，由 `WindowsPlatform` / `WindowsM2Services` 复用。
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultNetworkActions;

/// 从单一 `secret_ref` 解码出的 SFTP 认证凭据（不包含 Debug 实现，防日志泄露）。
pub enum SftpCredential {
    Password(Zeroizing<String>),
    PrivateKey {
        pem: Zeroizing<String>,
        passphrase: Option<Zeroizing<String>>,
    },
}

fn net_err(key: &str) -> LocalizedMessage {
    LocalizedMessage::new(key)
}

/// 校验并解码通用 UTF-8 密码凭据；FTPS 场景额外拒绝 CR/LF 防命令注入。
pub fn parse_password_credential(
    secret: &Zeroizing<Vec<u8>>,
    forbid_crlf: bool,
) -> Result<Zeroizing<String>, LocalizedMessage> {
    if secret.is_empty() {
        return Err(net_err("network.invalid_credential"));
    }
    let text = String::from_utf8(secret.as_slice().to_vec())
        .map_err(|_| net_err("network.invalid_credential"))?;
    let wrapped = Zeroizing::new(text);
    if wrapped.contains('\0') {
        return Err(net_err("network.invalid_credential"));
    }
    if forbid_crlf && (wrapped.contains('\r') || wrapped.contains('\n')) {
        return Err(net_err("network.invalid_credential"));
    }
    Ok(wrapped)
}

/// 按单 `secret_ref` 约定解析 SFTP 凭据：
/// 1. 原始 PEM（以 `-----BEGIN ` 开头）；
/// 2. JSON 对象 `{"kind":"ssh_key","private_key_pem":"...","passphrase":"..."}`；
/// 3. 其余非空 UTF-8 字符串一律视为密码。
pub fn parse_sftp_credential(
    secret: &Zeroizing<Vec<u8>>,
) -> Result<SftpCredential, LocalizedMessage> {
    let text = parse_password_credential(secret, false)?;
    let trimmed = text.trim();
    if trimmed.starts_with("-----BEGIN ") {
        return Ok(SftpCredential::PrivateKey {
            pem: Zeroizing::new(trimmed.to_owned()),
            passphrase: None,
        });
    }
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if value.get("kind").and_then(|v| v.as_str()) == Some("ssh_key") {
                let pem = value
                    .get("private_key_pem")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains('\0'))
                    .ok_or_else(|| net_err("network.invalid_credential"))?;
                let passphrase = match value.get("passphrase") {
                    None | Some(serde_json::Value::Null) => None,
                    Some(serde_json::Value::String(pass)) => {
                        if pass.contains('\0') {
                            return Err(net_err("network.invalid_credential"));
                        }
                        if pass.is_empty() {
                            None
                        } else {
                            Some(Zeroizing::new(pass.clone()))
                        }
                    }
                    Some(_) => return Err(net_err("network.invalid_credential")),
                };
                return Ok(SftpCredential::PrivateKey {
                    pem: Zeroizing::new(pem.to_owned()),
                    passphrase,
                });
            }
        }
    }
    Ok(SftpCredential::Password(text))
}

/// 常量时间比对 32 字节 SSH 主机公钥 SHA-256 指纹。
pub fn verify_host_key_sha256(actual: &[u8], expected: &[u8; 32]) -> bool {
    actual.len() == 32 && bool::from(actual.ct_eq(expected))
}

/// 锁定 FTPS 被动数据通道目标 IP 为已验控制通道 IP（彻底阻断 FTP Bounce SSRF）。
pub fn lock_passive_addr(reported: SocketAddr, control_ip: IpAddr) -> SocketAddr {
    SocketAddr::new(control_ip, reported.port())
}

/// 清洗邮件附件显示文件名（仅保留末级文件名，去除控制字符/路径分隔符/引号）。
pub fn sanitize_attachment_filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = leaf
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(*ch, '"' | '\\' | '/' | ':' | ';'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "attachment.bin".to_owned()
    } else {
        trimmed.chars().take(180).collect()
    }
}

/// 拨号前预解析 DNS 并拦截全部禁连地址（未指定/环回/链路本地/云元数据/多播/广播）。
/// 若域名返回任一禁连 IP，整次解析 fail-closed 拒绝（防双记录 DNS 重绑定）。
pub fn resolve_allowed_addrs(host: &str, port: u16) -> Result<Vec<SocketAddr>, LocalizedMessage> {
    if port == 0 {
        return Err(net_err("network.host_invalid"));
    }
    validate_network_host(host).map_err(|e| e.message)?;
    let resolved: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| net_err("network.resolve_failed"))?
        .collect();
    if resolved.is_empty() {
        return Err(net_err("network.resolve_failed"));
    }
    if resolved.iter().any(|addr| is_blocked_network_ip(addr.ip())) {
        return Err(net_err("network.host_blocked"));
    }
    Ok(resolved)
}

fn check_cancelled(control: &mut dyn OperationControl) -> Result<(), LocalizedMessage> {
    let empty = std::path::Path::new("");
    control
        .checkpoint(hajimi_core::Checkpoint::CopyChunk, empty, empty)
        .map_err(|_| net_err("network.cancelled"))
}

fn connect_first_allowed(
    addrs: &[SocketAddr],
    control: &mut dyn OperationControl,
    deadline: Instant,
) -> Result<(TcpStream, SocketAddr), LocalizedMessage> {
    let mut last_timed_out = false;
    for addr in addrs {
        check_cancelled(control)?;
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(net_err("network.timeout"));
        };
        let timeout = remaining.min(CONNECT_TIMEOUT);
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(stream) => {
                let io_timeout = remaining.min(IO_TIMEOUT);
                let _ = stream.set_read_timeout(Some(io_timeout));
                let _ = stream.set_write_timeout(Some(io_timeout));
                let _ = stream.set_nodelay(true);
                return Ok((stream, *addr));
            }
            Err(err) => {
                last_timed_out = err.kind() == io::ErrorKind::TimedOut;
            }
        }
    }
    if last_timed_out {
        Err(net_err("network.timeout"))
    } else {
        Err(net_err("network.connect_failed"))
    }
}

fn build_rustls_client_config() -> Result<Arc<rustls::ClientConfig>, LocalizedMessage> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err(net_err("network.tls_failed"));
    }
    // 修改点(S6-02): 锁定纯 Rust ring 加密后端（不引入 aws-lc-sys / NASM 工具链）
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| net_err("network.tls_failed"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn split_remote_parent_and_name(
    normalized_path: &str,
) -> Result<(Vec<String>, String), LocalizedMessage> {
    let segments: Vec<String> = normalized_path
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let (file_name, parent_dirs) = segments
        .split_last()
        .ok_or_else(|| net_err("network.invalid_remote_path"))?;
    Ok((parent_dirs.to_vec(), file_name.clone()))
}

struct PinnedHostKeyHandler {
    expected_sha256: [u8; 32],
    matched: Arc<AtomicBool>,
}

impl Handler for PinnedHostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = server_public_key.public_key().fingerprint(HashAlg::Sha256);
        let ok = verify_host_key_sha256(fp.as_bytes(), &self.expected_sha256);
        self.matched.store(ok, Ordering::SeqCst);
        Ok(ok)
    }
}

fn upload_sftp(
    request: &UploadFileRequest<'_>,
    reader: &mut dyn Read,
    control: &mut dyn OperationControl,
) -> Result<(), LocalizedMessage> {
    let expected_fp = request
        .host_key_sha256
        .ok_or_else(|| net_err("network.host_key_required"))?;
    if request.content_len > MAX_UPLOAD_BYTES {
        return Err(net_err("network.payload_too_large"));
    }
    let normalized_path = normalize_remote_path(request.remote_path).map_err(|e| e.message)?;
    let credential = parse_sftp_credential(request.secret)?;

    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let addrs = resolve_allowed_addrs(request.host, request.port)?;
    let (tcp_stream, _peer) = connect_first_allowed(&addrs, control, deadline)?;
    tcp_stream
        .set_nonblocking(true)
        .map_err(|_| net_err("network.connect_failed"))?;

    // 按需创建单线程 tokio runtime，上传结束立即销毁，确保托盘常驻 0 MB 额外内存开销
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|_| net_err("network.connect_failed"))?;

    runtime.block_on(async {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| net_err("network.timeout"))?;

        tokio::time::timeout(remaining, async {
            let tokio_stream = tokio::net::TcpStream::from_std(tcp_stream)
                .map_err(|_| net_err("network.connect_failed"))?;

            let ssh_config = russh::client::Config {
                inactivity_timeout: Some(IO_TIMEOUT),
                ..Default::default()
            };
            let matched = Arc::new(AtomicBool::new(false));
            let handler = PinnedHostKeyHandler {
                expected_sha256: expected_fp,
                matched: Arc::clone(&matched),
            };

            let mut session =
                match russh::client::connect_stream(Arc::new(ssh_config), tokio_stream, handler)
                    .await
                {
                    Ok(session) => session,
                    Err(_) => {
                        if !matched.load(Ordering::SeqCst) {
                            return Err(net_err("network.host_key_mismatch"));
                        }
                        return Err(net_err("network.connect_failed"));
                    }
                };

            // 防御性二次确认：若主机指纹未通过，绝不发送任何认证信息
            if !matched.load(Ordering::SeqCst) {
                return Err(net_err("network.host_key_mismatch"));
            }

            let authed = match &credential {
                SftpCredential::Password(password) => session
                    .authenticate_password(request.username, password.as_str())
                    .await
                    .map_err(|_| net_err("network.auth_failed"))?
                    .success(),
                SftpCredential::PrivateKey { pem, passphrase } => {
                    let key =
                        decode_secret_key(pem.as_str(), passphrase.as_deref().map(String::as_str))
                            .map_err(|_| net_err("network.invalid_credential"))?;
                    let best_hash = session
                        .best_supported_rsa_hash()
                        .await
                        .ok()
                        .flatten()
                        .flatten();
                    let key_with_hash = PrivateKeyWithHashAlg::new(Arc::new(key), best_hash);
                    session
                        .authenticate_publickey(request.username, key_with_hash)
                        .await
                        .map_err(|_| net_err("network.auth_failed"))?
                        .success()
                }
            };
            if !authed {
                return Err(net_err("network.auth_failed"));
            }

            let channel = session
                .channel_open_session()
                .await
                .map_err(|_| net_err("network.transfer_failed"))?;
            channel
                .request_subsystem(true, "sftp")
                .await
                .map_err(|_| net_err("network.transfer_failed"))?;

            let sftp_cfg = russh_sftp::client::Config {
                request_timeout_secs: IO_TIMEOUT.as_secs(),
                ..Default::default()
            };
            let sftp = SftpSession::new_with_config(channel.into_stream(), sftp_cfg)
                .await
                .map_err(|_| net_err("network.transfer_failed"))?;

            let (parent_dirs, _) = split_remote_parent_and_name(&normalized_path)?;
            let mut cur_dir = String::new();
            for segment in &parent_dirs {
                cur_dir.push('/');
                cur_dir.push_str(segment);
                if !sftp.try_exists(&cur_dir).await.unwrap_or(false) {
                    let _ = sftp.create_dir(&cur_dir).await;
                }
            }

            let flags = if request.overwrite {
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
            } else {
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE
            };

            let mut remote_file = match sftp.open_with_flags(&normalized_path, flags).await {
                Ok(file) => file,
                Err(_) => {
                    if !request.overwrite
                        && sftp.try_exists(&normalized_path).await.unwrap_or(false)
                    {
                        return Err(net_err("network.remote_exists"));
                    }
                    return Err(net_err("network.transfer_failed"));
                }
            };

            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            let mut total_written: u64 = 0;
            loop {
                if check_cancelled(control).is_err() {
                    let _ = remote_file.shutdown().await;
                    let _ = sftp.close().await;
                    return Err(net_err("network.cancelled"));
                }
                if Instant::now() >= deadline {
                    return Err(net_err("network.timeout"));
                }
                let n = reader
                    .read(&mut buf)
                    .map_err(|_| net_err("network.transfer_failed"))?;
                if n == 0 {
                    break;
                }
                total_written = total_written
                    .checked_add(n as u64)
                    .ok_or_else(|| net_err("network.payload_too_large"))?;
                if total_written > MAX_UPLOAD_BYTES {
                    return Err(net_err("network.payload_too_large"));
                }
                remote_file
                    .write_all(&buf[..n])
                    .await
                    .map_err(|_| net_err("network.transfer_failed"))?;
            }
            remote_file
                .flush()
                .await
                .map_err(|_| net_err("network.transfer_failed"))?;
            remote_file
                .shutdown()
                .await
                .map_err(|_| net_err("network.transfer_failed"))?;
            let _ = sftp.close().await;
            let _ = session
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await;
            Ok(())
        })
        .await
        .map_err(|_| net_err("network.timeout"))?
    })
}

fn upload_ftps(
    request: &UploadFileRequest<'_>,
    reader: &mut dyn Read,
    control: &mut dyn OperationControl,
    implicit: bool,
) -> Result<(), LocalizedMessage> {
    if request.content_len > MAX_UPLOAD_BYTES {
        return Err(net_err("network.payload_too_large"));
    }
    if request.username.contains('\r') || request.username.contains('\n') {
        return Err(net_err("network.invalid_credential"));
    }
    let password = parse_password_credential(request.secret, true)?;
    let normalized_path = normalize_remote_path(request.remote_path).map_err(|e| e.message)?;
    let (parent_dirs, file_name) = split_remote_parent_and_name(&normalized_path)?;

    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let addrs = resolve_allowed_addrs(request.host, request.port)?;
    let (tcp_stream, peer_addr) = connect_first_allowed(&addrs, control, deadline)?;
    let control_ip = peer_addr.ip();

    let tls_config = build_rustls_client_config()?;
    let connector = RustlsConnector::from(tls_config);

    let locked_passive_builder = move |reported: SocketAddr| -> suppaftp::FtpResult<TcpStream> {
        let locked = lock_passive_addr(reported, control_ip);
        let stream = TcpStream::connect_timeout(&locked, CONNECT_TIMEOUT)
            .map_err(FtpError::ConnectionError)?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_nodelay(true);
        Ok(stream)
    };

    let mut ftp = if implicit {
        let mut stream = RustlsFtpStream::connect_secure_implicit_with_stream(
            tcp_stream,
            connector,
            request.host,
        )
        .map_err(|_| net_err("network.tls_failed"))?
        .passive_stream_builder(locked_passive_builder);
        // 隐式 FTPS 显式要求 PBSZ 0 + PROT P，强制数据通道同样加密
        stream
            .custom_command("PBSZ 0", &[Status::CommandOk])
            .map_err(|_| net_err("network.tls_failed"))?;
        stream
            .custom_command("PROT P", &[Status::CommandOk])
            .map_err(|_| net_err("network.tls_failed"))?;
        stream
    } else {
        // 显式 FTPS：`into_secure` 自动发送 AUTH TLS + TLS 握手 + PBSZ 0 + PROT P
        RustlsFtpStream::connect_with_stream(tcp_stream)
            .map_err(|_| net_err("network.connect_failed"))?
            .passive_stream_builder(locked_passive_builder)
            .into_secure(connector, request.host)
            .map_err(|_| net_err("network.tls_failed"))?
    };

    ftp.set_mode(Mode::Passive);
    ftp.set_passive_nat_workaround(true);

    ftp.login(request.username, password.as_str())
        .map_err(|_| net_err("network.auth_failed"))?;
    ftp.transfer_type(FileType::Binary)
        .map_err(|_| net_err("network.transfer_failed"))?;

    if !parent_dirs.is_empty() {
        let _ = ftp.cwd("/");
        for segment in &parent_dirs {
            if ftp.cwd(segment).is_err() {
                ftp.mkdir(segment)
                    .map_err(|_| net_err("network.transfer_failed"))?;
                ftp.cwd(segment)
                    .map_err(|_| net_err("network.transfer_failed"))?;
            }
        }
    }

    if !request.overwrite && ftp.size(&file_name).is_ok() {
        let _ = ftp.quit();
        return Err(net_err("network.remote_exists"));
    }

    let mut transfer = ftp
        .put_with_stream(&file_name)
        .map_err(|_| net_err("network.transfer_failed"))?;

    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut total_written: u64 = 0;
    loop {
        if check_cancelled(control).is_err() {
            let _ = ftp.abort(transfer);
            let _ = ftp.quit();
            return Err(net_err("network.cancelled"));
        }
        if Instant::now() >= deadline {
            let _ = ftp.abort(transfer);
            let _ = ftp.quit();
            return Err(net_err("network.timeout"));
        }
        let n = reader
            .read(&mut buf)
            .map_err(|_| net_err("network.transfer_failed"))?;
        if n == 0 {
            break;
        }
        total_written = total_written
            .checked_add(n as u64)
            .ok_or_else(|| net_err("network.payload_too_large"))?;
        if total_written > MAX_UPLOAD_BYTES {
            let _ = ftp.abort(transfer);
            let _ = ftp.quit();
            return Err(net_err("network.payload_too_large"));
        }
        if transfer.write_all(&buf[..n]).is_err() {
            let _ = ftp.abort(transfer);
            let _ = ftp.quit();
            return Err(net_err("network.transfer_failed"));
        }
    }
    transfer
        .finish()
        .map_err(|_| net_err("network.transfer_failed"))?;
    let _ = ftp.quit();
    Ok(())
}

/// 构造脱敏且防头注入的 MIME 邮件消息（便于离线单测覆盖邮件构造边界）。
pub fn build_mime_message(
    request: &MailSendRequest<'_>,
    attachment_bytes: Option<Vec<u8>>,
) -> Result<Message, LocalizedMessage> {
    if validate_email_address(request.from).is_err() {
        return Err(net_err("network.mail_build_failed"));
    }
    if request.to.is_empty()
        || request.to.len() > MAX_MAIL_RECIPIENTS
        || request
            .to
            .iter()
            .any(|addr| validate_email_address(addr).is_err())
    {
        return Err(net_err("network.mail_build_failed"));
    }
    if request.subject.len() > MAX_MAIL_SUBJECT_BYTES
        || request
            .subject
            .chars()
            .any(|ch| matches!(ch, '\r' | '\n' | '\0'))
    {
        return Err(net_err("network.mail_build_failed"));
    }
    if request.body.len() > MAX_MAIL_BODY_BYTES || request.body.contains('\0') {
        return Err(net_err("network.mail_build_failed"));
    }

    let from_mb: Mailbox = request
        .from
        .parse()
        .map_err(|_| net_err("network.mail_build_failed"))?;
    let mut builder = Message::builder()
        .from(from_mb)
        .subject(request.subject.to_owned());
    for recipient in request.to {
        let to_mb: Mailbox = recipient
            .parse()
            .map_err(|_| net_err("network.mail_build_failed"))?;
        builder = builder.to(to_mb);
    }

    match attachment_bytes {
        Some(bytes) => {
            if bytes.len() as u64 > MAX_MAIL_ATTACHMENT_BYTES {
                return Err(net_err("network.payload_too_large"));
            }
            let filename =
                sanitize_attachment_filename(request.attachment_name.unwrap_or("attachment.bin"));
            let octet = ContentType::parse("application/octet-stream")
                .map_err(|_| net_err("network.mail_build_failed"))?;
            let multipart = MultiPart::mixed()
                .singlepart(SinglePart::plain(request.body.to_owned()))
                .singlepart(Attachment::new(filename).body(bytes, octet));
            builder
                .multipart(multipart)
                .map_err(|_| net_err("network.mail_build_failed"))
        }
        None => builder
            .header(ContentType::TEXT_PLAIN)
            .body(request.body.to_owned())
            .map_err(|_| net_err("network.mail_build_failed")),
    }
}

fn read_bounded_attachment(
    reader: &mut dyn Read,
    expected_len: u64,
    control: &mut dyn OperationControl,
) -> Result<Vec<u8>, LocalizedMessage> {
    if expected_len > MAX_MAIL_ATTACHMENT_BYTES {
        return Err(net_err("network.payload_too_large"));
    }
    let mut out = Vec::with_capacity((expected_len as usize).min(256 * 1024));
    let mut buf = [0u8; STREAM_CHUNK_BYTES];
    loop {
        check_cancelled(control)?;
        let n = reader
            .read(&mut buf)
            .map_err(|_| net_err("network.transfer_failed"))?;
        if n == 0 {
            break;
        }
        if (out.len() as u64)
            .checked_add(n as u64)
            .is_none_or(|total| total > MAX_MAIL_ATTACHMENT_BYTES)
        {
            return Err(net_err("network.payload_too_large"));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn send_mail_tls(
    request: &MailSendRequest<'_>,
    attachment: Option<&mut dyn Read>,
    control: &mut dyn OperationControl,
) -> Result<(), LocalizedMessage> {
    let password = parse_password_credential(request.secret, false)?;
    let attachment_bytes = match attachment {
        Some(reader) => Some(read_bounded_attachment(
            reader,
            request.attachment_len,
            control,
        )?),
        None => None,
    };
    let message = build_mime_message(request, attachment_bytes)?;

    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let addrs = resolve_allowed_addrs(request.host, request.port)?;
    let tls_params =
        TlsParameters::new(request.host.to_owned()).map_err(|_| net_err("network.tls_failed"))?;

    let mut last_err = net_err("network.connect_failed");
    for addr in addrs {
        check_cancelled(control)?;
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(net_err("network.timeout"));
        };
        let tls = match request.security {
            SmtpSecurity::Smtps => Tls::Wrapper(tls_params.clone()),
            SmtpSecurity::StartTls => Tls::Required(tls_params.clone()),
        };
        let creds = Credentials::new(request.username.to_owned(), password.as_str().to_owned());
        // 锁定已预解析的合法 IP，同时在 TlsParameters 中保留原域名用于 SNI 与证书校验，防止 DNS 重绑定
        let mailer = SmtpTransport::builder_dangerous(addr.ip().to_string())
            .port(request.port)
            .tls(tls)
            .credentials(creds)
            .timeout(Some(remaining.min(IO_TIMEOUT)))
            .build();
        match mailer.send(&message) {
            Ok(_) => return Ok(()),
            Err(err) => {
                last_err = if err.is_timeout() {
                    net_err("network.timeout")
                } else if err.is_permanent() {
                    net_err("network.auth_failed")
                } else if err.is_tls() {
                    net_err("network.tls_failed")
                } else {
                    net_err("network.transfer_failed")
                };
            }
        }
    }
    Err(last_err)
}

impl NetworkUploadProvider for DefaultNetworkActions {
    fn upload_file(
        &self,
        request: &UploadFileRequest<'_>,
        reader: &mut dyn Read,
        control: &mut dyn OperationControl,
    ) -> Result<(), LocalizedMessage> {
        match request.protocol {
            UploadProtocol::Sftp => upload_sftp(request, reader, control),
            UploadProtocol::FtpsExplicit => upload_ftps(request, reader, control, false),
            UploadProtocol::FtpsImplicit => upload_ftps(request, reader, control, true),
        }
    }
}

impl MailSendProvider for DefaultNetworkActions {
    fn send_mail(
        &self,
        request: &MailSendRequest<'_>,
        attachment: Option<&mut dyn Read>,
        control: &mut dyn OperationControl,
    ) -> Result<(), LocalizedMessage> {
        send_mail_tls(request, attachment, control)
    }
}
