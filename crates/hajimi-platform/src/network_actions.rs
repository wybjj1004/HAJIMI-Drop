//! 修改点(S6-02): 强制加密网络传输实现（SFTP / FTPS Explicit & Implicit / SMTPS / STARTTLS）。
//!
//! 安全不变量：
//! - 绝不提供明文 FTP 或明文 SMTP，绝不提供跳过 TLS 证书或 SSH 主机指纹校验的开关；
//! - SFTP 握手在发送任何认证载荷前以常量时间校验 `host_key_sha256`，临时单线程 tokio runtime 用完即释放（托盘 0 MB 常驻开销）；
//! - FTPS 强制 `AUTH TLS`/`PBSZ 0`/`PROT P`，且 PASV/EPSV 数据通道强制锁定已验控制通道 IP（防 FTP Bounce SSRF）；
//! - SMTP 仅使用 `Tls::Wrapper` (SMTPS) 或 `Tls::Required` (STARTTLS)，拨号前 DNS 预解析并锁定已验 IP，TLS SNI 保持原 `host`（防 DNS 重绑定与 SSRF）；
//! - 所有凭据以 `Zeroizing` 托管，所有错误仅输出脱敏结构化 `LocalizedMessage`。

use crate::{MailSendProvider, NetworkUploadProvider};
use base64::{engine::general_purpose, Engine as _};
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
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, RustlsConnector, RustlsFtpStream, Status};
use tokio::io::AsyncWriteExt;

/// TCP 连接超时（15 秒）。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 单次网络读写空闲超时（30 秒）。
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// 邮件发送与短操作总预算超时（120 秒）。
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);
/// 修改点(Phase B1): 流式文件上传最大总预算（30 分钟），分块读写仍受 30 秒空闲超时约束，避免慢网大文件误超时。
pub const MAX_UPLOAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(1800);
/// 流式分块大小（32 KiB，与 SFTP 单包写上限对齐）。
const STREAM_CHUNK_BYTES: usize = 32 * 1024;

/// 修改点(Phase B1): 远程加密端点探测结果（用于前端一键获取 SFTP 主机指纹或 FTPS 证书指纹）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadProbeResult {
    pub fingerprint_sha256: String,
    pub system_ca_trusted: Option<bool>,
}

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

// 修改点(Phase B1): 格式化 32 字节 SHA-256 摘要为标准 OpenSSH/TLS 指纹文本 `SHA256:<base64>`
pub fn format_sha256_fingerprint(digest: &[u8; 32]) -> String {
    format!("SHA256:{}", general_purpose::STANDARD_NO_PAD.encode(digest))
}

fn ring_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    // 修改点(S6-02): 锁定纯 Rust ring 加密后端（不引入 aws-lc-sys / NASM 工具链）
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

// 修改点(Phase B1): FTPS 证书 SHA-256 指纹固定验证器（用于局域网 NAS / 自建服务器自签证书，
// 强制常量时间比对叶证书 DER 的 SHA-256 摘要，并保留完整 TLS 1.2/1.3 握手签名校验）
#[derive(Debug)]
struct PinnedTlsCertVerifier {
    expected_sha256: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedTlsCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        if verify_host_key_sha256(&digest, &self.expected_sha256) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "pinned TLS certificate SHA-256 mismatch".to_owned(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

// 修改点(Phase B1 + Clippy): 使用语义化类型别名替代复杂嵌套泛型
type CapturedTlsProbe = Arc<Mutex<Option<([u8; 32], bool)>>>;

// 修改点(Phase B1): 仅用于用户主动点击「测试连接/获取指纹」的 TLS 证书捕获器（不发送任何认证凭据，握手后立即断开）
#[derive(Debug)]
struct ProbeTlsCertVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    system_verifier: Option<Arc<dyn ServerCertVerifier>>,
    captured: CapturedTlsProbe,
}

impl ServerCertVerifier for ProbeTlsCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest: [u8; 32] = Sha256::digest(end_entity.as_ref()).into();
        let trusted = self.system_verifier.as_ref().is_some_and(|v| {
            v.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
                .is_ok()
        });
        if let Ok(mut guard) = self.captured.lock() {
            *guard = Some((digest, trusted));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn load_system_root_store() -> Option<rustls::RootCertStore> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    (!roots.is_empty()).then_some(roots)
}

fn build_rustls_client_config(
    pinned_cert_sha256: Option<[u8; 32]>,
) -> Result<Arc<rustls::ClientConfig>, LocalizedMessage> {
    let provider = ring_crypto_provider();
    if let Some(expected_sha256) = pinned_cert_sha256 {
        let verifier = Arc::new(PinnedTlsCertVerifier {
            expected_sha256,
            provider: Arc::clone(&provider),
        });
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|_| net_err("network.tls_failed"))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        return Ok(Arc::new(config));
    }
    let roots = load_system_root_store().ok_or_else(|| net_err("network.tls_failed"))?;
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| net_err("network.tls_failed"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// 修改点(Phase B1): 拆分远程路径为 `(is_home_relative, parent_dirs, file_name)`，同时支持 `/dir/file` 与 `~/dir/file`。
pub fn split_remote_path(
    normalized_path: &str,
) -> Result<(bool, Vec<String>, String), LocalizedMessage> {
    let (is_home_relative, rest) = if let Some(stripped) = normalized_path.strip_prefix("~/") {
        (true, stripped)
    } else {
        (false, normalized_path.trim_start_matches('/'))
    };
    let segments: Vec<String> = rest
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let (file_name, parent_dirs) = segments
        .split_last()
        .ok_or_else(|| net_err("network.invalid_remote_path"))?;
    Ok((is_home_relative, parent_dirs.to_vec(), file_name.clone()))
}

// 修改点(A-P1-2): 增加 saw_key 区分「未到达密钥交换就断连」与「服务端公钥指纹不匹配」
struct PinnedHostKeyHandler {
    expected_sha256: [u8; 32],
    saw_key: Arc<AtomicBool>,
    matched: Arc<AtomicBool>,
}

impl Handler for PinnedHostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        self.saw_key.store(true, Ordering::SeqCst);
        let fp = server_public_key.public_key().fingerprint(HashAlg::Sha256);
        let ok = verify_host_key_sha256(fp.as_bytes(), &self.expected_sha256);
        self.matched.store(ok, Ordering::SeqCst);
        Ok(ok)
    }
}

struct ProbeSftpHostKeyHandler {
    captured: Arc<Mutex<Option<[u8; 32]>>>,
}

impl Handler for ProbeSftpHostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = server_public_key.public_key().fingerprint(HashAlg::Sha256);
        if let Ok(arr) = <[u8; 32]>::try_from(fp.as_bytes()) {
            if let Ok(mut guard) = self.captured.lock() {
                *guard = Some(arr);
            }
        }
        // 探测阶段捕获指纹后立即拒绝继续握手，绝不发送任何用户认证信息
        Ok(false)
    }
}

/// 修改点(Phase B1): 显式测试加密上传目标连通性并捕获 SFTP 主机公钥 / FTPS 叶证书 SHA-256 指纹。
/// 绝不自动联网、绝不发送任何凭据，严格复用 SSRF 地址过滤。
pub fn probe_upload_fingerprint(
    protocol: UploadProtocol,
    host: &str,
    port: u16,
) -> Result<UploadProbeResult, LocalizedMessage> {
    let deadline = Instant::now() + CONNECT_TIMEOUT + IO_TIMEOUT;
    let addrs = resolve_allowed_addrs(host, port)?;
    let mut control = hajimi_core::NoCancellation;
    let (tcp_stream, _peer) = connect_first_allowed(&addrs, &mut control, deadline)?;

    match protocol {
        UploadProtocol::Sftp => {
            tcp_stream
                .set_nonblocking(true)
                .map_err(|_| net_err("network.connect_failed"))?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .enable_time()
                .build()
                .map_err(|_| net_err("network.connect_failed"))?;
            let captured = Arc::new(Mutex::new(None::<[u8; 32]>));
            let handler = ProbeSftpHostKeyHandler {
                captured: Arc::clone(&captured),
            };
            // 修改点(Clippy): 去掉返回 () 的冗余 let _ 绑定
            runtime.block_on(async {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .unwrap_or(Duration::from_secs(5));
                let _ = tokio::time::timeout(remaining, async {
                    if let Ok(tokio_stream) = tokio::net::TcpStream::from_std(tcp_stream) {
                        let ssh_config = russh::client::Config {
                            inactivity_timeout: Some(IO_TIMEOUT),
                            ..Default::default()
                        };
                        let _ = russh::client::connect_stream(
                            Arc::new(ssh_config),
                            tokio_stream,
                            handler,
                        )
                        .await;
                    }
                })
                .await;
            });
            let digest = captured
                .lock()
                .ok()
                .and_then(|g| *g)
                .ok_or_else(|| net_err("network.connect_failed"))?;
            Ok(UploadProbeResult {
                fingerprint_sha256: format_sha256_fingerprint(&digest),
                system_ca_trusted: None,
            })
        }
        UploadProtocol::FtpsExplicit | UploadProtocol::FtpsImplicit => {
            let provider = ring_crypto_provider();
            let system_verifier: Option<Arc<dyn ServerCertVerifier>> = load_system_root_store()
                .and_then(|roots| {
                    rustls::client::WebPkiServerVerifier::builder_with_provider(
                        Arc::new(roots),
                        Arc::clone(&provider),
                    )
                    .build()
                    .ok()
                })
                .map(|v| v as Arc<dyn ServerCertVerifier>);
            let captured = Arc::new(Mutex::new(None::<([u8; 32], bool)>));
            let verifier = Arc::new(ProbeTlsCertVerifier {
                provider: Arc::clone(&provider),
                system_verifier,
                captured: Arc::clone(&captured),
            });
            let tls_config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .map_err(|_| net_err("network.tls_failed"))?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth();
            let connector = RustlsConnector::from(Arc::new(tls_config));
            let res = if matches!(protocol, UploadProtocol::FtpsImplicit) {
                RustlsFtpStream::connect_secure_implicit_with_stream(tcp_stream, connector, host)
                    .map(|mut s| {
                        let _ = s.quit();
                    })
            } else {
                // 修改点(A-P1-3): 显式 FTPS 先区分控制通道建连失败，再发起 AUTH TLS 握手捕获证书
                let plain = RustlsFtpStream::connect_with_stream(tcp_stream)
                    .map_err(|_| net_err("network.connect_failed"))?;
                plain.into_secure(connector, host).map(|mut s| {
                    let _ = s.quit();
                })
            };
            let Some((digest, trusted)) = captured.lock().ok().and_then(|g| *g) else {
                let _ = res;
                return Err(net_err("network.tls_failed"));
            };
            Ok(UploadProbeResult {
                fingerprint_sha256: format_sha256_fingerprint(&digest),
                system_ca_trusted: Some(trusted),
            })
        }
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
    let (is_home_relative, parent_dirs, file_name) = split_remote_path(&normalized_path)?;
    // 修改点(Phase B1): ~/... 转为 SFTP 协议相对用户主目录路径，/... 保留绝对路径
    let effective_path = if is_home_relative {
        if parent_dirs.is_empty() {
            file_name.clone()
        } else {
            format!("{}/{}", parent_dirs.join("/"), file_name)
        }
    } else {
        normalized_path.clone()
    };
    let credential = parse_sftp_credential(request.secret)?;

    let deadline = Instant::now() + MAX_UPLOAD_TOTAL_TIMEOUT;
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
            let saw_key = Arc::new(AtomicBool::new(false));
            let matched = Arc::new(AtomicBool::new(false));
            let handler = PinnedHostKeyHandler {
                expected_sha256: expected_fp,
                saw_key: Arc::clone(&saw_key),
                matched: Arc::clone(&matched),
            };

            let mut session =
                match russh::client::connect_stream(Arc::new(ssh_config), tokio_stream, handler)
                    .await
                {
                    Ok(session) => session,
                    Err(_) => {
                        // 修改点(A-P1-2): 仅当服务端提供了主机密钥且不匹配时报告 host_key_mismatch，否则按连接失败处理
                        if saw_key.load(Ordering::SeqCst) && !matched.load(Ordering::SeqCst) {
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

            let mut cur_dir = String::new();
            for segment in &parent_dirs {
                if !cur_dir.is_empty() || !is_home_relative {
                    cur_dir.push('/');
                }
                cur_dir.push_str(segment);
                if !sftp.try_exists(&cur_dir).await.unwrap_or(false)
                    && sftp.create_dir(&cur_dir).await.is_err()
                    && !sftp.try_exists(&cur_dir).await.unwrap_or(false)
                {
                    return Err(net_err("network.transfer_failed"));
                }
            }

            let flags = if request.overwrite {
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
            } else {
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE
            };

            let mut remote_file = match sftp.open_with_flags(&effective_path, flags).await {
                Ok(file) => file,
                Err(_) => {
                    if !request.overwrite && sftp.try_exists(&effective_path).await.unwrap_or(false)
                    {
                        return Err(net_err("network.remote_exists"));
                    }
                    return Err(net_err("network.transfer_failed"));
                }
            };

            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            let mut total_written: u64 = 0;
            let transfer_result: Result<(), LocalizedMessage> = async {
                loop {
                    if check_cancelled(control).is_err() {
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
                    tokio::time::timeout(IO_TIMEOUT, remote_file.write_all(&buf[..n]))
                        .await
                        .map_err(|_| net_err("network.timeout"))?
                        .map_err(|_| net_err("network.transfer_failed"))?;
                }
                tokio::time::timeout(IO_TIMEOUT, remote_file.flush())
                    .await
                    .map_err(|_| net_err("network.timeout"))?
                    .map_err(|_| net_err("network.transfer_failed"))?;
                tokio::time::timeout(IO_TIMEOUT, remote_file.shutdown())
                    .await
                    .map_err(|_| net_err("network.timeout"))?
                    .map_err(|_| net_err("network.transfer_failed"))?;
                Ok(())
            }
            .await;

            if let Err(err) = transfer_result {
                let _ = remote_file.shutdown().await;
                // 仅当本次新建独占文件（!overwrite）时清理残缺远端文件，绝不误删已有同名文件
                if !request.overwrite {
                    let _ = sftp.remove_file(&effective_path).await;
                }
                let _ = sftp.close().await;
                return Err(err);
            }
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
    let (is_home_relative, parent_dirs, file_name) = split_remote_path(&normalized_path)?;

    let deadline = Instant::now() + MAX_UPLOAD_TOTAL_TIMEOUT;
    let addrs = resolve_allowed_addrs(request.host, request.port)?;
    let (tcp_stream, peer_addr) = connect_first_allowed(&addrs, control, deadline)?;
    let control_ip = peer_addr.ip();

    let tls_config = build_rustls_client_config(request.tls_cert_sha256)?;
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

    // 修改点(Phase B1): 绝对路径始终显式 cwd("/")（修复根目录遗漏与吞错），~/ 相对路径留在用户主目录
    if !is_home_relative {
        ftp.cwd("/")
            .map_err(|_| net_err("network.transfer_failed"))?;
    }
    for segment in &parent_dirs {
        // 修改点(A-P1-3): 并发建目录时 mkdir 可能因目录已被同伴创建而返回 550，忽略 mkdir 错误并以最终 cwd 结果为准
        if ftp.cwd(segment).is_err() {
            let _ = ftp.mkdir(segment);
            ftp.cwd(segment)
                .map_err(|_| net_err("network.transfer_failed"))?;
        }
    }

    // 修改点(Phase B1): !overwrite 使用 SIZE + NLST 双校验，兼容禁 SIZE 或空文件服务器
    if !request.overwrite {
        let exists_by_size = ftp.size(&file_name).is_ok();
        let exists_by_list = !exists_by_size
            && ftp
                .nlst(Some(&file_name))
                .map(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry.trim().rsplit('/').next() == Some(file_name.as_str()))
                })
                .unwrap_or(false);
        if exists_by_size || exists_by_list {
            let _ = ftp.quit();
            return Err(net_err("network.remote_exists"));
        }
    }

    let mut transfer = ftp
        .put_with_stream(&file_name)
        .map_err(|_| net_err("network.transfer_failed"))?;

    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut total_written: u64 = 0;
    // 修改点(A-P1-1): 统一收口 FTPS 流式读写全部异常路径（含 reader.read / checked_add），确保中止传输、清理 !overwrite 残缺文件并退出会话
    let stream_err: Option<LocalizedMessage> = loop {
        if check_cancelled(control).is_err() {
            break Some(net_err("network.cancelled"));
        }
        if Instant::now() >= deadline {
            break Some(net_err("network.timeout"));
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(_) => break Some(net_err("network.transfer_failed")),
        };
        if n == 0 {
            break None;
        }
        let Some(next_total) = total_written.checked_add(n as u64) else {
            break Some(net_err("network.payload_too_large"));
        };
        total_written = next_total;
        if total_written > MAX_UPLOAD_BYTES {
            break Some(net_err("network.payload_too_large"));
        }
        if transfer.write_all(&buf[..n]).is_err() {
            break Some(net_err("network.transfer_failed"));
        }
    };
    if let Some(err) = stream_err {
        let _ = ftp.abort(transfer);
        if !request.overwrite {
            let _ = ftp.rm(&file_name);
        }
        let _ = ftp.quit();
        return Err(err);
    }
    if transfer.finish().is_err() {
        if !request.overwrite {
            let _ = ftp.rm(&file_name);
        }
        let _ = ftp.quit();
        return Err(net_err("network.transfer_failed"));
    }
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
