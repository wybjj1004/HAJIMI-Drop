//! 修改点(S6-02): 加密网络动作安全边界与 MockPlatform 离线单测（零外网依赖）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hajimi_core::{
    Checkpoint, FsErrorKind, MailSendRequest, NoCancellation, OperationControl, SmtpSecurity,
    UploadFileRequest, UploadProtocol, Zeroizing, MAX_MAIL_ATTACHMENT_BYTES, MAX_MAIL_BODY_BYTES,
    MAX_MAIL_RECIPIENTS, MAX_MAIL_SUBJECT_BYTES, MAX_UPLOAD_BYTES,
};
use hajimi_platform::mock::MockPlatform;
use hajimi_platform::network_actions::{
    build_mime_message, format_sha256_fingerprint, lock_passive_addr, parse_password_credential,
    parse_sftp_credential, probe_upload_fingerprint, resolve_allowed_addrs,
    sanitize_attachment_filename, split_remote_path, verify_host_key_sha256, DefaultNetworkActions,
    SftpCredential,
};
use hajimi_platform::{
    MailSendProvider, NetworkUploadProvider, PlatformErrorKind, PlatformOperation,
};
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

struct CancelledControl;
impl OperationControl for CancelledControl {
    fn checkpoint(&mut self, _: Checkpoint, _: &Path, _: &Path) -> Result<(), FsErrorKind> {
        Err(FsErrorKind::Cancelled)
    }
}

#[test]
fn sftp_credential_parser_handles_password_pem_json_and_rejects_malformed() {
    let pw = Zeroizing::new(b"s3cr3t-pass!".to_vec());
    match parse_sftp_credential(&pw).expect("password") {
        SftpCredential::Password(v) => assert_eq!(v.as_str(), "s3cr3t-pass!"),
        SftpCredential::PrivateKey { .. } => panic!("expected password"),
    }

    let raw_pem = Zeroizing::new(
        b"-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----".to_vec(),
    );
    match parse_sftp_credential(&raw_pem).expect("raw pem") {
        SftpCredential::PrivateKey { pem, passphrase } => {
            assert!(pem.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
            assert!(passphrase.is_none());
        }
        SftpCredential::Password(_) => panic!("expected private key"),
    }

    let json_key = Zeroizing::new(
        br#"{"kind":"ssh_key","private_key_pem":"-----BEGIN OPENSSH PRIVATE KEY-----\nXYZ\n-----END OPENSSH PRIVATE KEY-----","passphrase":"unlock-me"}"#
            .to_vec(),
    );
    match parse_sftp_credential(&json_key).expect("json key") {
        SftpCredential::PrivateKey { pem, passphrase } => {
            assert!(pem.contains("XYZ"));
            assert_eq!(passphrase.as_deref().map(String::as_str), Some("unlock-me"));
        }
        SftpCredential::Password(_) => panic!("expected private key"),
    }

    // 含大括号但不是 kind=ssh_key 的普通密码必须保留为密码模式
    let brace_pw = Zeroizing::new(br#"{"not_ssh":true}"#.to_vec());
    match parse_sftp_credential(&brace_pw).expect("brace password") {
        SftpCredential::Password(v) => assert_eq!(v.as_str(), r#"{"not_ssh":true}"#),
        SftpCredential::PrivateKey { .. } => panic!("expected password"),
    }

    // 畸形 ssh_key JSON 或包含 NUL 必须拒绝且错误不包含凭据原文
    let bad_json = Zeroizing::new(br#"{"kind":"ssh_key","private_key_pem":""}"#.to_vec());
    let err = parse_sftp_credential(&bad_json)
        .err()
        .expect("empty pem rejected");
    assert_eq!(err.key, "network.invalid_credential");
    assert!(err.params.is_empty());

    let nul_secret = Zeroizing::new(b"abc\0def".to_vec());
    let err = parse_password_credential(&nul_secret, false).expect_err("nul rejected");
    assert_eq!(err.key, "network.invalid_credential");

    let crlf_secret = Zeroizing::new(b"pass\r\nDELE evil".to_vec());
    let err = parse_password_credential(&crlf_secret, true).expect_err("ftps crlf rejected");
    assert_eq!(err.key, "network.invalid_credential");
}

#[test]
fn host_key_pinning_and_ftp_bounce_lock_enforced() {
    let expected = [0xABu8; 32];
    assert!(verify_host_key_sha256(&expected, &expected));

    let mut flipped = expected;
    flipped[31] ^= 0x01;
    assert!(!verify_host_key_sha256(&flipped, &expected));
    assert!(!verify_host_key_sha256(&expected[..16], &expected));

    // 即使服务端在 PASV 中返回云元数据或环回 IP，也强制锁定回已验控制通道 IP
    let control_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 10, 50));
    let bounce_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 21456);
    let locked = lock_passive_addr(bounce_target, control_ip);
    assert_eq!(locked.ip(), control_ip);
    assert_eq!(locked.port(), 21456);
}

#[test]
fn dns_pre_resolution_blocks_ssrf_targets_and_allows_lan_nas() {
    for blocked in [
        "localhost",
        "sub.localhost",
        "127.0.0.1",
        "::1",
        "0.0.0.0",
        "169.254.169.254",
        "fe80::1",
        "224.0.0.1",
        "255.255.255.255",
    ] {
        let err = resolve_allowed_addrs(blocked, 22).expect_err(blocked);
        assert_eq!(err.key, "network.host_blocked", "host={blocked}");
    }

    for invalid in ["sftp://nas.local", ""] {
        let err = resolve_allowed_addrs(invalid, 22).expect_err(invalid);
        assert_eq!(err.key, "network.host_invalid", "host={invalid}");
    }

    assert_eq!(
        resolve_allowed_addrs("192.168.1.20", 0)
            .expect_err("port 0")
            .key,
        "network.host_invalid"
    );

    // 局域网 RFC1918 NAS 与公网 IP 应允许通过预检
    let lan = resolve_allowed_addrs("192.168.1.20", 22).expect("lan nas allowed");
    assert_eq!(
        lan,
        vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
            22
        )]
    );
    let v6_public = resolve_allowed_addrs("2001:db8::42", 465).expect("public v6 allowed");
    assert_eq!(
        v6_public,
        vec![SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 0x0042)),
            465
        )]
    );
}

#[test]
fn mime_message_builder_sanitizes_attachments_and_blocks_header_injection() {
    assert_eq!(
        sanitize_attachment_filename("../../evil\r\n\"file.pdf"),
        "evilfile.pdf"
    );
    assert_eq!(sanitize_attachment_filename("///"), "attachment.bin");

    let secret = Zeroizing::new(b"mail-pass".to_vec());
    let to = vec!["bob@example.com".to_owned()];
    let valid_req = MailSendRequest {
        security: SmtpSecurity::Smtps,
        host: "smtp.example.com",
        port: 465,
        username: "alice@example.com",
        from: "alice@example.com",
        to: &to,
        subject: "Monthly invoice",
        body: "See attached PDF.",
        attachment_name: Some("C:\\dir\\invoice.pdf"),
        attachment_len: 4,
        secret: &secret,
    };
    let msg = build_mime_message(&valid_req, Some(b"%PDF".to_vec())).expect("valid mime");
    let formatted = String::from_utf8(msg.formatted()).expect("utf8 mime");
    assert!(formatted.contains("Subject: Monthly invoice"));
    assert!(formatted.contains("invoice.pdf"));
    assert!(!formatted.contains("mail-pass"));

    // 主题换行头注入必须拒绝
    let injected = MailSendRequest {
        subject: "Hi\r\nBcc: attacker@evil.test",
        ..valid_req
    };
    assert_eq!(
        build_mime_message(&injected, None)
            .expect_err("crlf subject")
            .key,
        "network.mail_build_failed"
    );

    // 超长主题/正文/超量收件人必须拒绝
    let huge_subject = "a".repeat(MAX_MAIL_SUBJECT_BYTES + 1);
    let over_subj = MailSendRequest {
        subject: &huge_subject,
        ..valid_req
    };
    assert_eq!(
        build_mime_message(&over_subj, None)
            .expect_err("over subject")
            .key,
        "network.mail_build_failed"
    );

    let huge_body = "b".repeat(MAX_MAIL_BODY_BYTES + 1);
    let over_body = MailSendRequest {
        body: &huge_body,
        ..valid_req
    };
    assert_eq!(
        build_mime_message(&over_body, None)
            .expect_err("over body")
            .key,
        "network.mail_build_failed"
    );

    let too_many_to: Vec<String> = (0..=MAX_MAIL_RECIPIENTS)
        .map(|i| format!("u{i}@example.com"))
        .collect();
    let over_rcpt = MailSendRequest {
        to: &too_many_to,
        ..valid_req
    };
    assert_eq!(
        build_mime_message(&over_rcpt, None)
            .expect_err("over rcpt")
            .key,
        "network.mail_build_failed"
    );
}

#[test]
fn default_network_actions_fail_closed_before_dialing() {
    let secret = Zeroizing::new(b"top-secret-password".to_vec());
    let mut reader = Cursor::new(b"hello".to_vec());
    let mut control = NoCancellation;

    // SFTP 缺少主机指纹直接拒绝
    let req_no_fp = UploadFileRequest {
        protocol: UploadProtocol::Sftp,
        host: "192.168.1.20",
        port: 22,
        username: "user",
        remote_path: "/backup/a.txt",
        host_key_sha256: None,
        tls_cert_sha256: None,
        overwrite: false,
        secret: &secret,
        content_len: 5,
    };
    assert_eq!(
        DefaultNetworkActions
            .upload_file(&req_no_fp, &mut reader, &mut control)
            .expect_err("missing host key")
            .key,
        "network.host_key_required"
    );

    // SSRF 禁连地址（169.254.169.254）在拨号前被拒绝
    let req_ssrf = UploadFileRequest {
        protocol: UploadProtocol::FtpsExplicit,
        host: "169.254.169.254",
        port: 21,
        username: "user",
        remote_path: "/backup/a.txt",
        host_key_sha256: None,
        tls_cert_sha256: None,
        overwrite: true,
        secret: &secret,
        content_len: 5,
    };
    assert_eq!(
        DefaultNetworkActions
            .upload_file(&req_ssrf, &mut reader, &mut control)
            .expect_err("ssrf blocked")
            .key,
        "network.host_blocked"
    );

    // 超大上传负载在拨号前拒绝
    let req_huge = UploadFileRequest {
        content_len: MAX_UPLOAD_BYTES + 1,
        host: "192.168.1.20",
        ..req_ssrf
    };
    assert_eq!(
        DefaultNetworkActions
            .upload_file(&req_huge, &mut reader, &mut control)
            .expect_err("payload too large")
            .key,
        "network.payload_too_large"
    );

    // 邮件附件超限或提前取消均在拨号前拒绝
    let to = vec!["bob@example.com".to_owned()];
    let mail_huge = MailSendRequest {
        security: SmtpSecurity::StartTls,
        host: "192.168.1.20",
        port: 587,
        username: "alice@example.com",
        from: "alice@example.com",
        to: &to,
        subject: "Test",
        body: "Body",
        attachment_name: Some("big.bin"),
        attachment_len: MAX_MAIL_ATTACHMENT_BYTES + 1,
        secret: &secret,
    };
    let mut att_reader = Cursor::new(b"x".to_vec());
    assert_eq!(
        DefaultNetworkActions
            .send_mail(&mail_huge, Some(&mut att_reader), &mut control)
            .expect_err("mail attachment too large")
            .key,
        "network.payload_too_large"
    );

    let mail_cancel = MailSendRequest {
        attachment_len: 1,
        ..mail_huge
    };
    let mut cancelled = CancelledControl;
    assert_eq!(
        DefaultNetworkActions
            .send_mail(&mail_cancel, Some(&mut att_reader), &mut cancelled)
            .expect_err("mail cancelled")
            .key,
        "network.cancelled"
    );
}

#[test]
fn mock_platform_records_uploads_and_mails_with_fault_injection() {
    let mut mock = MockPlatform::default();
    let secret = Zeroizing::new(b"never-recorded".to_vec());
    let mut control = NoCancellation;

    let upload_req = UploadFileRequest {
        protocol: UploadProtocol::Sftp,
        host: "nas.example.com",
        port: 22,
        username: "backup",
        remote_path: "/archive/report.pdf",
        host_key_sha256: Some([0x11u8; 32]),
        tls_cert_sha256: Some([0x22u8; 32]),
        overwrite: false,
        secret: &secret,
        content_len: 7,
    };
    let mut payload = Cursor::new(b"PDFDATA".to_vec());
    mock.upload_file(&upload_req, &mut payload, &mut control)
        .expect("mock upload");
    assert_eq!(mock.recorded_uploads().len(), 1);
    assert_eq!(mock.recorded_uploads()[0].payload, b"PDFDATA");
    assert_eq!(
        mock.recorded_uploads()[0].tls_cert_sha256,
        Some([0x22u8; 32])
    );

    mock.set_failure(
        PlatformOperation::NetworkUpload,
        Some(PlatformErrorKind::Io),
    );
    let mut payload2 = Cursor::new(b"PDFDATA".to_vec());
    let err = mock
        .upload_file(&upload_req, &mut payload2, &mut control)
        .expect_err("injected fault");
    assert_eq!(err.key, "platform.operation_failed");
    assert_eq!(mock.recorded_uploads().len(), 1);

    let to = vec!["bob@example.com".to_owned()];
    let mail_req = MailSendRequest {
        security: SmtpSecurity::Smtps,
        host: "smtp.example.com",
        port: 465,
        username: "bot@example.com",
        from: "bot@example.com",
        to: &to,
        subject: "Report",
        body: "Attached",
        attachment_name: Some("report.pdf"),
        attachment_len: 7,
        secret: &secret,
    };
    let mut att = Cursor::new(b"PDFDATA".to_vec());
    mock.send_mail(&mail_req, Some(&mut att), &mut control)
        .expect("mock mail");
    assert_eq!(mock.recorded_mails().len(), 1);
    assert_eq!(
        mock.recorded_mails()[0].attachment_bytes.as_deref(),
        Some(b"PDFDATA".as_slice())
    );
}

// 修改点(A-P0-1 + Phase B1 离线单测): 覆盖指纹格式化往返、绝对/主目录相对路径拆分与探测 SSRF/端口前置拦截
#[test]
fn fingerprint_formatting_remote_path_split_and_probe_ssrf_guards_work_offline() {
    let digest = [0x5Au8; 32];
    let formatted = format_sha256_fingerprint(&digest);
    assert!(formatted.starts_with("SHA256:"));
    assert!(!formatted.contains('='));
    let parsed = hajimi_core::parse_host_key_sha256(&formatted).expect("round-trip fingerprint");
    assert_eq!(parsed, digest);

    assert_eq!(
        split_remote_path("/archive/2026/report.pdf").expect("absolute remote path"),
        (
            false,
            vec!["archive".to_owned(), "2026".to_owned()],
            "report.pdf".to_owned()
        )
    );
    assert_eq!(
        split_remote_path("~/uploads/report.pdf").expect("home-relative nested path"),
        (true, vec!["uploads".to_owned()], "report.pdf".to_owned())
    );
    assert_eq!(
        split_remote_path("~/report.pdf").expect("home-relative root file"),
        (true, vec![], "report.pdf".to_owned())
    );
    for invalid in ["", "/", "~/", "///"] {
        assert_eq!(
            split_remote_path(invalid).expect_err(invalid).key,
            "network.invalid_remote_path"
        );
    }

    for protocol in [
        UploadProtocol::Sftp,
        UploadProtocol::FtpsExplicit,
        UploadProtocol::FtpsImplicit,
    ] {
        for blocked in ["127.0.0.1", "169.254.169.254", "localhost"] {
            assert_eq!(
                probe_upload_fingerprint(protocol, blocked, 22)
                    .expect_err(blocked)
                    .key,
                "network.host_blocked"
            );
        }
        assert_eq!(
            probe_upload_fingerprint(protocol, "nas.example.com", 0)
                .expect_err("port 0")
                .key,
            "network.host_invalid"
        );
        assert_eq!(
            probe_upload_fingerprint(protocol, "", 22)
                .expect_err("empty host")
                .key,
            "network.host_invalid"
        );
    }
}
