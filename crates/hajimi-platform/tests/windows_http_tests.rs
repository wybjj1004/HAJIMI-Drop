#![allow(clippy::unwrap_used, clippy::expect_used)]

use hajimi_core::updater::{
    check_for_updates, download_verified_installer, sign_manifest_envelope, UpdateManifest,
    UpdateMode, UPDATE_MANIFEST_SCHEMA_VERSION,
};
use hajimi_platform::{mock::MockHttpsClient, HttpsClient, UpdaterError, UpdaterErrorKind};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

type TestResult = Result<(), Box<dyn Error>>;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hajimi-s5-06-http-{label}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(data).into();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[test]
fn mock_https_client_bounded_read_download_oversize_and_fault_injection() -> TestResult {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MockHttpsClient>();

    let mock = MockHttpsClient::new();
    let client: &dyn HttpsClient = &mock;

    let manifest_url = "https://updates.example.com/v1/manifest.json";
    let payload_url = "https://releases.example.com/v0.2.0/setup.exe";
    mock.set_response(manifest_url, b"hello-manifest".to_vec());
    mock.set_response(payload_url, vec![0xABu8; 64]);

    // Bounded GET succeeds within limit and rejects oversize.
    assert_eq!(
        client.get_bytes_bounded(manifest_url, 64)?,
        b"hello-manifest"
    );
    assert_eq!(
        client.get_bytes_bounded(payload_url, 32).unwrap_err().kind,
        UpdaterErrorKind::DownloadTooLarge
    );

    // Unknown URL returns 404 HttpStatus.
    let not_found = client
        .get_bytes_bounded("https://updates.example.com/missing", 64)
        .unwrap_err();
    assert_eq!(not_found.kind, UpdaterErrorKind::HttpStatus);
    assert_eq!(not_found.message.key, "updater.http_status");

    // Non-HTTPS URL rejected.
    assert_eq!(
        client
            .get_bytes_bounded("http://updates.example.com/v1/manifest.json", 64)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::InvalidUrl
    );

    // Bounded download writes file cleanly, enforces create_new, and rejects oversize without writing.
    let dir = TempDir::new("mock-dl");
    let ok_path = dir.path().join("setup.exe");
    let written = client.download_to_file_bounded(payload_url, &ok_path, 64)?;
    assert_eq!(written, 64);
    assert_eq!(fs::read(&ok_path)?, vec![0xABu8; 64]);

    // Refuses to overwrite an existing destination path.
    assert_eq!(
        client
            .download_to_file_bounded(payload_url, &ok_path, 64)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::IoError
    );

    let oversize_path = dir.path().join("too-big.exe");
    assert_eq!(
        client
            .download_to_file_bounded(payload_url, &oversize_path, 16)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::DownloadTooLarge
    );
    assert!(!oversize_path.exists());

    // Per-URL error and global fault injection.
    let tls_url = "https://bad-cert.example.com/manifest.json";
    mock.set_url_error(tls_url, UpdaterError::tls_error());
    assert_eq!(
        client.get_bytes_bounded(tls_url, 64).unwrap_err().kind,
        UpdaterErrorKind::TlsError
    );

    mock.set_global_fault(Some(UpdaterError::network_error()));
    assert_eq!(
        client.get_bytes_bounded(manifest_url, 64).unwrap_err().kind,
        UpdaterErrorKind::NetworkError
    );
    mock.set_global_fault(None);
    assert_eq!(
        client.get_bytes_bounded(manifest_url, 64)?,
        b"hello-manifest"
    );
    assert!(!mock.requested_urls().is_empty());
    mock.clear_recorded();
    assert!(mock.requested_urls().is_empty());

    // Verify core download_verified_installer works cleanly through MockHttpsClient after check_for_updates.
    let staging = TempDir::new("mock-e2e");
    let manifest = UpdateManifest {
        schema_version: UPDATE_MANIFEST_SCHEMA_VERSION,
        version: "0.2.0".to_owned(),
        published_at: "2026-12-17T00:00:00Z".to_owned(),
        installer_url: payload_url.to_owned(),
        installer_sha256: sha256_hex(&[0xABu8; 64]),
        portable_url: "https://releases.example.com/v0.2.0/portable.zip".to_owned(),
        portable_sha256: sha256_hex(b"zip"),
        notes_url: "https://releases.example.com/v0.2.0/notes".to_owned(),
    };
    let (signed_envelope, verifying_key) = sign_manifest_envelope(&manifest, &[0x44u8; 32])?;
    mock.set_response(manifest_url, signed_envelope);
    let check = check_for_updates(
        client,
        manifest_url,
        "0.1.0",
        UpdateMode::Installed,
        &verifying_key,
    )?;
    let verified_manifest = check.verified.expect("sealed verified manifest present");
    let verified = download_verified_installer(
        client,
        &verified_manifest,
        UpdateMode::Installed,
        staging.path(),
    )?;
    assert_eq!(verified.size_bytes, 64);
    assert_eq!(fs::read(&verified.path)?, vec![0xABu8; 64]);

    // Invalid manifest URL never invokes MockHttpsClient in check_for_updates.
    mock.clear_recorded();
    let _ = check_for_updates(
        client,
        "http://updates.example.com/v1/manifest.json",
        "0.1.0",
        UpdateMode::Installed,
        &[1u8; 32],
    )
    .unwrap_err();
    assert!(mock.requested_urls().is_empty());
    Ok(())
}

#[cfg(windows)]
mod windows_tests {
    use super::*;
    use hajimi_platform::windows_http::{
        check_transfer_deadline, is_redirect_status, map_win32_error_code, parse_https_parts,
        resolve_redirect_url, tls_protocol_flags, validate_content_length, WindowsHttpsClient,
    };
    use std::time::{Duration, Instant};
    use windows::Win32::Networking::WinHttp::{
        ERROR_WINHTTP_SECURE_CERT_CN_INVALID, ERROR_WINHTTP_SECURE_CERT_REVOKED,
        ERROR_WINHTTP_SECURE_INVALID_CA, ERROR_WINHTTP_TIMEOUT, WINHTTP_FLAG_SECURE_PROTOCOL_SSL2,
        WINHTTP_FLAG_SECURE_PROTOCOL_SSL3, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1,
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_1, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    };

    #[test]
    fn windows_http_parses_urls_validates_tls_flags_and_maps_errors() -> TestResult {
        let default_port = parse_https_parts("https://Releases.Example.COM")?;
        assert_eq!(default_port.host, "releases.example.com");
        assert_eq!(default_port.port, 443);
        assert_eq!(default_port.path_and_query, "/");

        let explicit_443 =
            parse_https_parts("https://cdn.example.org:443/v2/setup.exe?arch=x64#sig")?;
        assert_eq!(explicit_443.host, "cdn.example.org");
        assert_eq!(explicit_443.port, 443);
        assert_eq!(explicit_443.path_and_query, "/v2/setup.exe?arch=x64");
        assert_eq!(
            parse_https_parts("https://cdn.example.org:8443/v2/setup.exe")
                .unwrap_err()
                .kind,
            UpdaterErrorKind::InvalidUrl
        );

        let query_only = parse_https_parts("https://cdn.example.org?v=2")?;
        assert_eq!(query_only.path_and_query, "/?v=2");

        // TLS protocol masks MUST only permit TLS 1.2 / TLS 1.3 and NEVER SSL2/SSL3/TLS1.0/TLS1.1.
        let (preferred, fallback) = tls_protocol_flags();
        let forbidden = WINHTTP_FLAG_SECURE_PROTOCOL_SSL2
            | WINHTTP_FLAG_SECURE_PROTOCOL_SSL3
            | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1
            | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_1;
        assert_eq!(preferred & forbidden, 0);
        assert_eq!(fallback & forbidden, 0);
        assert_ne!(preferred & WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, 0);
        assert_ne!(preferred & WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3, 0);
        assert_eq!(fallback, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2);

        // Redirect status detection.
        for code in [301, 302, 303, 307, 308] {
            assert!(is_redirect_status(code));
        }
        for code in [200, 204, 304, 400, 403, 404, 500] {
            assert!(!is_redirect_status(code));
        }

        // Content-Length bound enforcement.
        validate_content_length(None, 100)?;
        validate_content_length(Some(100), 100)?;
        assert_eq!(
            validate_content_length(Some(101), 100).unwrap_err().kind,
            UpdaterErrorKind::DownloadTooLarge
        );

        // Win32 error classification hides raw OS prose and isolates TLS errors cleanly.
        for tls_code in [
            ERROR_WINHTTP_SECURE_CERT_CN_INVALID,
            ERROR_WINHTTP_SECURE_CERT_REVOKED,
            ERROR_WINHTTP_SECURE_INVALID_CA,
        ] {
            let err = map_win32_error_code(tls_code);
            assert_eq!(err.kind, UpdaterErrorKind::TlsError);
            assert_eq!(err.message.key, "updater.tls_error");
        }
        let timeout_err = map_win32_error_code(ERROR_WINHTTP_TIMEOUT);
        assert_eq!(timeout_err.kind, UpdaterErrorKind::NetworkError);
        assert_eq!(timeout_err.message.key, "updater.network_error");
        Ok(())
    }

    #[test]
    fn windows_http_redirect_resolution_blocks_downgrades_and_private_hosts() -> TestResult {
        let base = "https://releases.example.com/v1/dir/manifest.json?channel=stable";

        // Safe relative, origin-relative, query-relative, scheme-relative, and HTTPS redirects.
        assert_eq!(
            resolve_redirect_url(base, "next.json")?,
            "https://releases.example.com/v1/dir/next.json"
        );
        assert_eq!(
            resolve_redirect_url(base, "../v2/manifest.json?sig=1")?,
            "https://releases.example.com/v1/v2/manifest.json?sig=1"
        );
        assert_eq!(
            resolve_redirect_url(base, "/releases/setup.exe")?,
            "https://releases.example.com/releases/setup.exe"
        );
        assert_eq!(
            resolve_redirect_url(base, "?mirror=2")?,
            "https://releases.example.com/v1/dir/manifest.json?mirror=2"
        );
        assert_eq!(
            resolve_redirect_url(base, "//cdn.example.org/files/setup.exe")?,
            "https://cdn.example.org/files/setup.exe"
        );
        assert_eq!(
            resolve_redirect_url(base, "HTTPS://CDN.Example.Org:443/files/setup.exe")?,
            "https://CDN.Example.Org:443/files/setup.exe"
        );
        // RFC 3986 fragment stripping strictly precedes `?` query splitting.
        assert_eq!(
            resolve_redirect_url(base, "#frag?query")?,
            "https://releases.example.com/v1/dir/manifest.json?channel=stable"
        );
        assert_eq!(
            resolve_redirect_url(base, "next.json#frag?query")?,
            "https://releases.example.com/v1/dir/next.json"
        );
        assert_eq!(
            resolve_redirect_url(base, "next.json?ok=1#frag?ignored=2")?,
            "https://releases.example.com/v1/dir/next.json?ok=1"
        );

        // Unsafe redirects (including non-ASCII UTF-8 locations & non-443 ports) MUST be blocked
        // cleanly with RedirectBlocked and NEVER panic.
        let blocked_targets = [
            "",
            "   ",
            "foo:bar\u{00e9}",
            "a:\u{4e2d}\u{6587}\u{5b57}",
            "https://cdn.example.org:8443/files/setup.exe",
            "http://releases.example.com/setup.exe",
            "HTTP://releases.example.com/setup.exe",
            "file:///C:/Windows/System32/cmd.exe",
            "ftp://releases.example.com/setup.exe",
            "javascript:alert(1)",
            "https://localhost/setup.exe",
            "https://sub.localhost/setup.exe",
            "https://localhost.localdomain/setup.exe",
            "https://127.0.0.1/setup.exe",
            "https://10.0.0.1/setup.exe",
            "https://172.16.0.1/setup.exe",
            "https://192.168.1.5/setup.exe",
            "https://169.254.169.254/latest/meta-data",
            "https://[::1]/setup.exe",
            "//127.0.0.1/setup.exe",
            "//localhost/setup.exe",
            "https://alice@releases.example.com/setup.exe",
            "https://releases.example.com/\r\nX-Injected: 1",
            "https://releases.example.com/with space",
            "https://releases.example.com\\evil",
        ];
        for bad_loc in blocked_targets {
            let err = resolve_redirect_url(base, bad_loc).unwrap_err();
            assert_eq!(
                err.kind,
                UpdaterErrorKind::RedirectBlocked,
                "must block redirect {bad_loc:?}"
            );
            assert_eq!(err.message.key, "updater.redirect_blocked");
        }
        Ok(())
    }

    #[test]
    fn windows_https_client_offline_validation_and_session_init_smoke() -> TestResult {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WindowsHttpsClient>();

        let client = WindowsHttpsClient::new();

        // 1. Offline WinHTTP session initialization smoke test (no network socket opened).
        client.verify_session_initialization()?;

        // 2. Non-HTTPS / localhost / private IP URLs fail immediately before any OS socket call.
        for bad_url in [
            "http://releases.example.com/manifest.json",
            "file:///C:/manifest.json",
            "https://localhost/manifest.json",
            "https://127.0.0.1/manifest.json",
            "https://[::1]/manifest.json",
        ] {
            let err = client.get_bytes_bounded(bad_url, 1024).unwrap_err();
            assert_eq!(err.kind, UpdaterErrorKind::InvalidUrl);
        }

        // 3. Unsafe destination path (UNC / relative) fails before any network call or file create.
        let dir = TempDir::new("winhttp-offline");
        let dest = dir.path().join("never-created.exe");
        let err = client
            .download_to_file_bounded("http://releases.example.com/setup.exe", &dest, 1024)
            .unwrap_err();
        assert_eq!(err.kind, UpdaterErrorKind::InvalidUrl);
        assert!(!dest.exists());

        let err = client
            .download_to_file_bounded(
                "https://releases.example.com/setup.exe",
                Path::new(r"\\server\share\setup.exe"),
                1024,
            )
            .unwrap_err();
        assert_eq!(err.kind, UpdaterErrorKind::IoError);

        let err = client
            .download_to_file_bounded(
                "https://releases.example.com/setup.exe",
                Path::new("relative-setup.exe"),
                1024,
            )
            .unwrap_err();
        assert_eq!(err.kind, UpdaterErrorKind::IoError);

        Ok(())
    }

    #[test]
    fn transfer_deadline_helper_enforces_expiry_deterministically() {
        let now = Instant::now();
        let future = now + Duration::from_secs(10);
        assert!(check_transfer_deadline(future, now).is_ok());

        let exact = check_transfer_deadline(now, now).unwrap_err();
        assert_eq!(exact.kind, UpdaterErrorKind::NetworkError);

        let expired = check_transfer_deadline(now, future).unwrap_err();
        assert_eq!(expired.kind, UpdaterErrorKind::NetworkError);
    }
}
