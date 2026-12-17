#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use hajimi_core::updater::{
    check_for_updates, decode_public_key_b64, download_verified_installer,
    download_verified_installer_with_limit, parse_https_url, parse_sha256_hex, validate_https_url,
    verify_signed_envelope, HttpsClient, SemVer, SignedUpdateEnvelope, UpdateManifest, UpdateMode,
    UpdaterError, UpdaterErrorKind, DEFAULT_RELEASE_PUBLIC_KEY_B64, DEFAULT_UPDATE_MANIFEST_URL,
    MAX_ARTIFACT_BYTES, MAX_ENVELOPE_BYTES, UPDATE_MANIFEST_SCHEMA_VERSION,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

type TestResult = Result<(), Box<dyn Error>>;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hajimi-s5-06-updater-{label}-{}-{}-{}",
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

#[derive(Default)]
struct StubHttpsClient {
    responses: Mutex<BTreeMap<String, Vec<u8>>>,
    calls: Mutex<Vec<String>>,
    /// If set, `download_to_file_bounded` writes these bytes then returns this error to
    /// verify that `download_verified_installer` cleans up any partial temp file left behind.
    dirty_partial_failure: Mutex<Option<(Vec<u8>, UpdaterError)>>,
    /// If true, `download_to_file_bounded` ignores `max_bytes` and writes full configured bytes
    /// so we can test `updater.rs`'s own post-download read-back cap defense-in-depth.
    ignore_limit_on_write: Mutex<bool>,
}

impl StubHttpsClient {
    fn with_response(url: &str, body: Vec<u8>) -> Self {
        let client = Self::default();
        client.set(url, body);
        client
    }

    fn set(&self, url: &str, body: Vec<u8>) {
        self.responses.lock().unwrap().insert(url.to_owned(), body);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl HttpsClient for StubHttpsClient {
    fn get_bytes_bounded(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, UpdaterError> {
        self.calls.lock().unwrap().push(url.to_owned());
        let body = self
            .responses
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| UpdaterError::http_status(404))?;
        if body.len() as u64 > max_bytes {
            return Err(UpdaterError::download_too_large(max_bytes));
        }
        Ok(body)
    }

    fn download_to_file_bounded(
        &self,
        url: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<u64, UpdaterError> {
        self.calls.lock().unwrap().push(url.to_owned());
        if let Some((partial, err)) = self.dirty_partial_failure.lock().unwrap().clone() {
            fs::write(destination, partial).map_err(|_| UpdaterError::io_error())?;
            return Err(err);
        }
        let body = self
            .responses
            .lock()
            .unwrap()
            .get(url)
            .cloned()
            .ok_or_else(|| UpdaterError::http_status(404))?;
        let ignore_limit = *self.ignore_limit_on_write.lock().unwrap();
        if !ignore_limit && body.len() as u64 > max_bytes {
            return Err(UpdaterError::download_too_large(max_bytes));
        }
        fs::write(destination, &body).map_err(|_| UpdaterError::io_error())?;
        Ok(body.len() as u64)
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

fn test_keypair(seed_byte: u8) -> (SigningKey, [u8; 32]) {
    let signing = SigningKey::from_bytes(&[seed_byte; 32]);
    let verifying = signing.verifying_key().to_bytes();
    (signing, verifying)
}

fn sample_manifest(version: &str, installer_bytes: &[u8], portable_bytes: &[u8]) -> UpdateManifest {
    UpdateManifest {
        schema_version: UPDATE_MANIFEST_SCHEMA_VERSION,
        version: version.to_owned(),
        published_at: "2026-12-17T00:00:00Z".to_owned(),
        installer_url: format!("https://releases.example.com/v{version}/HAJIMI-Drop-Setup.exe"),
        installer_sha256: sha256_hex(installer_bytes),
        portable_url: format!("https://releases.example.com/v{version}/HAJIMI-Drop-Portable.zip"),
        portable_sha256: sha256_hex(portable_bytes),
        notes_url: format!("https://releases.example.com/notes#v{version}"),
    }
}

fn sign_manifest(signing: &SigningKey, manifest: &UpdateManifest) -> Vec<u8> {
    let manifest_json = serde_json::to_string(manifest).unwrap();
    sign_raw_json(signing, &manifest_json)
}

fn sign_raw_json(signing: &SigningKey, manifest_json: &str) -> Vec<u8> {
    let sig = signing.sign(manifest_json.as_bytes());
    let envelope = SignedUpdateEnvelope {
        manifest_json: manifest_json.to_owned(),
        signature_base64: BASE64_STANDARD.encode(sig.to_bytes()),
    };
    serde_json::to_vec(&envelope).unwrap()
}

#[test]
fn default_constants_are_valid_and_non_weak() -> TestResult {
    assert_eq!(UPDATE_MANIFEST_SCHEMA_VERSION, 1);
    assert_eq!(MAX_ENVELOPE_BYTES, 256 * 1024);
    assert_eq!(MAX_ARTIFACT_BYTES, 256 * 1024 * 1024);

    let key_bytes = decode_public_key_b64(DEFAULT_RELEASE_PUBLIC_KEY_B64)?;
    let vk = VerifyingKey::from_bytes(&key_bytes).map_err(|e| format!("{e}"))?;
    assert!(!vk.is_weak());

    validate_https_url(DEFAULT_UPDATE_MANIFEST_URL)?;
    Ok(())
}

#[test]
fn valid_ed25519_signature_detects_newer_and_equal_versions() -> TestResult {
    let (signing, verifying) = test_keypair(0x42);
    let installer = b"signed-installer-payload-v0.2.0";
    let portable = b"signed-portable-zip-v0.2.0";
    let manifest = sample_manifest("0.2.0", installer, portable);
    let envelope = sign_manifest(&signing, &manifest);

    let url = "https://updates.example.com/v1/manifest.json";
    let client = StubHttpsClient::with_response(url, envelope);

    let newer = check_for_updates(&client, url, "0.1.0", UpdateMode::Installed, &verifying)?;
    assert!(newer.update_available);
    assert!(newer.signature_verified);
    assert_eq!(newer.mode, UpdateMode::Installed);
    assert_eq!(newer.current_version, "0.1.0");
    assert_eq!(newer.manifest.as_ref(), Some(&manifest));

    let same = check_for_updates(&client, url, "0.2.0", UpdateMode::Installed, &verifying)?;
    assert!(!same.update_available);
    assert!(same.signature_verified);
    assert!(same.manifest.is_none());
    Ok(())
}

#[test]
fn forged_wrong_key_tampered_and_malformed_signatures_rejected_before_parsing() -> TestResult {
    let (signing, verifying) = test_keypair(0x11);
    let (_, wrong_verifying) = test_keypair(0x22);
    let manifest = sample_manifest("0.2.0", b"bin", b"zip");
    let valid_envelope_bytes = sign_manifest(&signing, &manifest);

    // 1. Wrong verifying key.
    let err = verify_signed_envelope(&valid_envelope_bytes, &wrong_verifying).unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::SignatureInvalid);
    assert_eq!(err.message.key, "updater.signature_invalid");

    // 2. Tamper 1 byte inside manifest_json after signing.
    let mut envelope: SignedUpdateEnvelope = serde_json::from_slice(&valid_envelope_bytes)?;
    envelope.manifest_json = envelope.manifest_json.replacen("0.2.0", "0.2.1", 1);
    let err = verify_signed_envelope(&serde_json::to_vec(&envelope)?, &verifying).unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::SignatureInvalid);

    // 3. Tamper 1 bit in signature.
    let mut envelope: SignedUpdateEnvelope = serde_json::from_slice(&valid_envelope_bytes)?;
    let mut sig_raw = BASE64_STANDARD
        .decode(&envelope.signature_base64)
        .map_err(|e| format!("{e}"))?;
    sig_raw[0] ^= 0x01;
    envelope.signature_base64 = BASE64_STANDARD.encode(&sig_raw);
    let err = verify_signed_envelope(&serde_json::to_vec(&envelope)?, &verifying).unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::SignatureInvalid);

    // 4. Malformed base64 & wrong signature length.
    let bad_b64 = serde_json::to_vec(&SignedUpdateEnvelope {
        manifest_json: serde_json::to_string(&manifest)?,
        signature_base64: "not-valid-base64!!!".to_owned(),
    })?;
    assert_eq!(
        verify_signed_envelope(&bad_b64, &verifying)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::SignatureInvalid
    );
    let short_sig = serde_json::to_vec(&SignedUpdateEnvelope {
        manifest_json: serde_json::to_string(&manifest)?,
        signature_base64: BASE64_STANDARD.encode([0u8; 32]),
    })?;
    assert_eq!(
        verify_signed_envelope(&short_sig, &verifying)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::SignatureInvalid
    );

    // 5. Forged signature on completely invalid JSON must still fail with SignatureInvalid,
    // proving untrusted manifest JSON is NEVER parsed before Ed25519 verification passes.
    let forged_garbage = serde_json::to_vec(&SignedUpdateEnvelope {
        manifest_json: "{{{ not even json".to_owned(),
        signature_base64: BASE64_STANDARD.encode([0xAAu8; 64]),
    })?;
    assert_eq!(
        verify_signed_envelope(&forged_garbage, &verifying)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::SignatureInvalid
    );

    // 6. Weak small-order Ed25519 public key (identity point) rejected.
    let mut identity_point = [0u8; 32];
    identity_point[0] = 1;
    assert_eq!(
        verify_signed_envelope(&valid_envelope_bytes, &identity_point)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::InvalidPublicKey
    );

    // 7. Oversize envelope rejected.
    let oversized = vec![b' '; (MAX_ENVELOPE_BYTES + 1) as usize];
    assert_eq!(
        verify_signed_envelope(&oversized, &verifying)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::EnvelopeTooLarge
    );

    // 8. Unknown fields rejected on both envelope and manifest.
    let unknown_env = br#"{"manifest_json":"{}","signature_base64":"","extra":1}"#;
    assert_eq!(
        verify_signed_envelope(unknown_env, &verifying)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::InvalidEnvelope
    );
    let signed_unknown_field = sign_raw_json(
        &signing,
        &format!(
            r#"{{"schema_version":1,"version":"0.2.0","published_at":"2026-12-17T00:00:00Z","installer_url":"https://releases.example.com/a.exe","installer_sha256":"{}","portable_url":"https://releases.example.com/a.zip","portable_sha256":"{}","notes_url":"https://releases.example.com/notes","unexpected":true}}"#,
            sha256_hex(b"a"),
            sha256_hex(b"b")
        ),
    );
    assert_eq!(
        verify_signed_envelope(&signed_unknown_field, &verifying)
            .unwrap_err()
            .kind,
        UpdaterErrorKind::InvalidManifest
    );

    // 9. Future schema version returns UnsupportedSchema even with extra fields.
    let signed_v2 = sign_raw_json(
        &signing,
        r#"{"schema_version":2,"future_field":"value","version":"0.3.0"}"#,
    );
    let err = verify_signed_envelope(&signed_v2, &verifying).unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::UnsupportedSchema);
    assert_eq!(err.message.key, "updater.unsupported_schema");
    assert_eq!(err.message.params.get("actual"), Some(&Value::from(2)));
    assert_eq!(err.message.params.get("expected"), Some(&Value::from(1)));

    Ok(())
}

#[test]
fn unsafe_and_non_https_urls_rejected_across_manifest_and_client_boundary() -> TestResult {
    let invalid_urls = [
        "",
        "http://releases.example.com/manifest.json",
        "HTTP://releases.example.com/manifest.json",
        "file:///C:/Windows/win.ini",
        "ftp://releases.example.com/manifest.json",
        "javascript:alert(1)",
        "https://localhost/manifest.json",
        "https://sub.localhost/manifest.json",
        "https://localhost./manifest.json",
        "https://printer.local/manifest.json",
        "https://service.internal/manifest.json",
        "https://router.home.arpa/manifest.json",
        "https://intranet/manifest.json",
        "https://127.0.0.1/manifest.json",
        "https://10.0.0.1/manifest.json",
        "https://172.16.0.1/manifest.json",
        "https://192.168.1.1/manifest.json",
        "https://169.254.169.254/latest/meta-data",
        "https://100.64.0.1/manifest.json",
        "https://0.0.0.0/manifest.json",
        "https://0177.0.0.1/manifest.json",
        "https://2130706433/manifest.json",
        "https://[::1]/manifest.json",
        "https://[::]/manifest.json",
        "https://[fc00::1]/manifest.json",
        "https://[fe80::1]/manifest.json",
        "https://[::ffff:127.0.0.1]/manifest.json",
        "https://alice@releases.example.com/manifest.json",
        "https://releases.example.com:0/manifest.json",
        "https://releases.example.com:99999/manifest.json",
        "https://releases.example.com:0443/manifest.json",
        "https://releases.example.com/a b",
        "https://releases.example.com/a\nb",
        "https://releases.example.com/a\rb",
        "https://releases.example.com\\evil",
        "https://releases.example.com/\u{202E}exe.pdf",
        "https://-bad.example.com/manifest.json",
        "https://bad-.example.com/manifest.json",
    ];

    let (signing, verifying) = test_keypair(0x33);
    let client = StubHttpsClient::default();

    for bad in invalid_urls {
        let err = validate_https_url(bad).unwrap_err();
        assert_eq!(
            err.kind,
            UpdaterErrorKind::InvalidUrl,
            "must reject {bad:?}"
        );

        // Manifest URL must be rejected BEFORE any HttpsClient call.
        let check_err = check_for_updates(&client, bad, "0.1.0", UpdateMode::Installed, &verifying)
            .unwrap_err();
        assert_eq!(check_err.kind, UpdaterErrorKind::InvalidUrl);
    }
    assert!(
        client.calls().is_empty(),
        "invalid manifest URLs must never invoke HttpsClient"
    );

    // Also verify bad installer_url / portable_url / notes_url inside a validly signed manifest.
    for bad in [
        "http://releases.example.com/pkg.exe",
        "https://127.0.0.1/pkg.exe",
        "https://[::1]/pkg.exe",
        "https://localhost/pkg.exe",
    ] {
        let mut m1 = sample_manifest("0.2.0", b"a", b"b");
        m1.installer_url = bad.to_owned();
        assert_eq!(
            verify_signed_envelope(&sign_manifest(&signing, &m1), &verifying)
                .unwrap_err()
                .kind,
            UpdaterErrorKind::InvalidUrl
        );

        let mut m2 = sample_manifest("0.2.0", b"a", b"b");
        m2.portable_url = bad.to_owned();
        assert_eq!(
            verify_signed_envelope(&sign_manifest(&signing, &m2), &verifying)
                .unwrap_err()
                .kind,
            UpdaterErrorKind::InvalidUrl
        );

        let mut m3 = sample_manifest("0.2.0", b"a", b"b");
        m3.notes_url = bad.to_owned();
        assert_eq!(
            verify_signed_envelope(&sign_manifest(&signing, &m3), &verifying)
                .unwrap_err()
                .kind,
            UpdaterErrorKind::InvalidUrl
        );
    }

    // Valid URL parsing sanity check.
    let parsed =
        parse_https_url("https://Updates.Example.COM:8443/v1/manifest.json?ch=stable#top")?;
    assert_eq!(parsed.host, "updates.example.com");
    assert_eq!(parsed.port, 8443);
    assert_eq!(parsed.path_and_query, "/v1/manifest.json?ch=stable");
    Ok(())
}

#[test]
fn semver_ordering_and_downgrade_rejection() -> TestResult {
    let ordered = [
        "0.1.0-alpha",
        "0.1.0-alpha.1",
        "0.1.0-alpha.beta",
        "0.1.0-beta",
        "0.1.0-beta.2",
        "0.1.0-beta.11",
        "0.1.0-rc.1",
        "0.1.0",
        "0.1.1",
        "0.2.0-rc.1",
        "0.2.0",
        "1.0.0",
    ];
    let parsed: Vec<SemVer> = ordered.iter().map(|s| SemVer::parse(s).unwrap()).collect();
    for pair in parsed.windows(2) {
        assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
    }
    assert_eq!(parsed[0].to_string(), "0.1.0-alpha");

    for bad in [
        "",
        "v1.0.0",
        "1.0",
        "0.0.0.1",
        "01.0.0",
        "1.02.0",
        "1.0.0-01",
        "1.0.0+build.1",
        "1.0.0-",
        "1.0.0-alpha..1",
        "1.0.0 ",
    ] {
        assert_eq!(
            SemVer::parse(bad).unwrap_err().kind,
            UpdaterErrorKind::InvalidVersion,
            "must reject {bad:?}"
        );
    }

    let (signing, verifying) = test_keypair(0x55);
    let url = "https://updates.example.com/v1/manifest.json";

    // Strict downgrade rejected (0.1.9 < 0.2.0).
    let older_manifest = sample_manifest("0.1.9", b"a", b"b");
    let client = StubHttpsClient::with_response(url, sign_manifest(&signing, &older_manifest));
    let err =
        check_for_updates(&client, url, "0.2.0", UpdateMode::Installed, &verifying).unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::VersionDowngrade);
    assert_eq!(err.message.key, "updater.version_downgrade");
    assert_eq!(
        err.message.params.get("remote"),
        Some(&Value::from("0.1.9"))
    );
    assert_eq!(
        err.message.params.get("current"),
        Some(&Value::from("0.2.0"))
    );

    // Pre-release of current version is also a downgrade (0.2.0-rc.1 < 0.2.0).
    let prerelease_manifest = sample_manifest("0.2.0-rc.1", b"a", b"b");
    client.set(url, sign_manifest(&signing, &prerelease_manifest));
    let err =
        check_for_updates(&client, url, "0.2.0", UpdateMode::Installed, &verifying).unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::VersionDowngrade);

    // Stable release upgrades over pre-release (0.2.0 > 0.2.0-rc.1).
    let stable_manifest = sample_manifest("0.2.0", b"a", b"b");
    client.set(url, sign_manifest(&signing, &stable_manifest));
    let res = check_for_updates(
        &client,
        url,
        "0.2.0-rc.1",
        UpdateMode::Installed,
        &verifying,
    )?;
    assert!(res.update_available);
    assert_eq!(
        res.manifest.as_ref().map(|m| m.version.as_str()),
        Some("0.2.0")
    );
    Ok(())
}

#[test]
fn installed_mode_verifies_sha256_and_deletes_temp_on_mismatch_or_oversize() -> TestResult {
    let installer_bytes = b"MZ-verified-hajimi-installer-binary-payload-v0.2.0";
    let portable_bytes = b"PK-portable-archive";
    let manifest = sample_manifest("0.2.0", installer_bytes, portable_bytes);
    let staging = TempDir::new("installed");

    // 1. Valid download succeeds and leaves zero .part files behind.
    let client = StubHttpsClient::with_response(&manifest.installer_url, installer_bytes.to_vec());
    let verified =
        download_verified_installer(&client, &manifest, UpdateMode::Installed, staging.path())?;
    assert_eq!(verified.version, "0.2.0");
    assert_eq!(verified.size_bytes, installer_bytes.len() as u64);
    assert_eq!(verified.sha256, sha256_hex(installer_bytes));
    assert_eq!(verified.path.parent(), Some(staging.path()));
    assert_eq!(fs::read(&verified.path)?, installer_bytes);
    let entries: Vec<PathBuf> = fs::read_dir(staging.path())?
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries, vec![verified.path.clone()]);

    // 2. 1-byte checksum mismatch deletes temp file immediately.
    let mismatch_dir = TempDir::new("mismatch");
    let mut tampered = installer_bytes.to_vec();
    tampered[0] ^= 0xFF;
    let bad_client = StubHttpsClient::with_response(&manifest.installer_url, tampered);
    let err = download_verified_installer(
        &bad_client,
        &manifest,
        UpdateMode::Installed,
        mismatch_dir.path(),
    )
    .unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::ChecksumMismatch);
    assert_eq!(err.message.key, "updater.checksum_mismatch");
    assert_eq!(
        fs::read_dir(mismatch_dir.path())?.count(),
        0,
        "mismatched temp installer must be deleted immediately"
    );

    // 3. Client error that leaves a dirty partial temp file is cleaned up immediately.
    let dirty_dir = TempDir::new("dirty-partial");
    let dirty_client = StubHttpsClient::default();
    *dirty_client.dirty_partial_failure.lock().unwrap() = Some((
        b"partial-junk".to_vec(),
        UpdaterError::download_too_large(64),
    ));
    let err = download_verified_installer(
        &dirty_client,
        &manifest,
        UpdateMode::Installed,
        dirty_dir.path(),
    )
    .unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::DownloadTooLarge);
    assert_eq!(
        fs::read_dir(dirty_dir.path())?.count(),
        0,
        "partial temp file left by failing transport must be deleted"
    );

    // 4. Oversize artifact caught by both transport cap and updater's own post-download read cap.
    let oversize_dir = TempDir::new("oversize");
    let big_bytes = vec![0x5Au8; 128];
    let big_manifest = sample_manifest("0.2.1", &big_bytes, portable_bytes);
    let leaky_client = StubHttpsClient::with_response(&big_manifest.installer_url, big_bytes);
    *leaky_client.ignore_limit_on_write.lock().unwrap() = true;
    let err = download_verified_installer_with_limit(
        &leaky_client,
        &big_manifest,
        UpdateMode::Installed,
        oversize_dir.path(),
        64,
    )
    .unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::DownloadTooLarge);
    assert_eq!(
        fs::read_dir(oversize_dir.path())?.count(),
        0,
        "oversize temp file must be deleted immediately"
    );

    // 5. Relative staging directory is rejected before touching network.
    let no_net_client = StubHttpsClient::default();
    let err = download_verified_installer(
        &no_net_client,
        &manifest,
        UpdateMode::Installed,
        Path::new("relative/staging"),
    )
    .unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::InvalidStagingDir);
    assert!(no_net_client.calls().is_empty());

    // 5b. Windows junction / reparse point staging directory is rejected before touching network.
    #[cfg(windows)]
    {
        let junction_parent = TempDir::new("junction-parent");
        let real_target = TempDir::new("junction-target");
        let junction_path = junction_parent.path().join("staged-link");
        let status = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&junction_path)
            .arg(real_target.path())
            .status()?;
        assert!(status.success());
        let err = download_verified_installer(
            &no_net_client,
            &manifest,
            UpdateMode::Installed,
            &junction_path,
        )
        .unwrap_err();
        assert_eq!(err.kind, UpdaterErrorKind::InvalidStagingDir);
        assert!(no_net_client.calls().is_empty());
        let _ = fs::remove_dir(&junction_path);
    }

    // 6. Invalid SHA-256 hex in manifest rejected cleanly.
    assert_eq!(
        parse_sha256_hex("deadbeef").unwrap_err().kind,
        UpdaterErrorKind::InvalidManifest
    );
    Ok(())
}

#[test]
fn portable_mode_returns_verified_metadata_and_strictly_forbids_installer_download() -> TestResult {
    let (signing, verifying) = test_keypair(0x77);
    let installer = b"setup-exe-bytes";
    let portable = b"portable-zip-bytes";
    let manifest = sample_manifest("0.3.0", installer, portable);
    let manifest_url = "https://updates.example.com/v1/manifest.json";

    let client = StubHttpsClient::with_response(manifest_url, sign_manifest(&signing, &manifest));
    client.set(&manifest.installer_url, installer.to_vec());

    // 1. Portable check_for_updates returns verified metadata & portable download details.
    let check = check_for_updates(
        &client,
        manifest_url,
        "0.2.0",
        UpdateMode::Portable,
        &verifying,
    )?;
    assert!(check.update_available);
    assert!(check.signature_verified);
    assert_eq!(check.mode, UpdateMode::Portable);
    let verified_manifest = check.manifest.expect("manifest present");
    assert_eq!(verified_manifest.portable_url, manifest.portable_url);
    assert_eq!(verified_manifest.portable_sha256, manifest.portable_sha256);
    assert_eq!(client.calls(), vec![manifest_url.to_owned()]);

    // 2. Portable download_verified_installer MUST fail immediately without network or disk I/O.
    let parent = TempDir::new("portable-no-touch");
    let non_existent_staging = parent.path().join("must-not-be-created");
    let err = download_verified_installer(
        &client,
        &verified_manifest,
        UpdateMode::Portable,
        &non_existent_staging,
    )
    .unwrap_err();
    assert_eq!(err.kind, UpdaterErrorKind::PortableSelfUpdateForbidden);
    assert_eq!(err.message.key, "updater.portable_download_forbidden");
    assert_eq!(
        client.calls().len(),
        1,
        "portable mode must never call HttpsClient for installer download"
    );
    assert!(
        !non_existent_staging.exists(),
        "portable mode must never create staging dir or write files"
    );
    Ok(())
}

fn extract_placeholders(template: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' {
            let mut name = String::new();
            for next in chars.by_ref() {
                if next == '}' {
                    if !name.is_empty() {
                        out.insert(name);
                    }
                    break;
                }
                name.push(next);
            }
        }
    }
    out
}

#[test]
fn updater_locale_keys_and_placeholders_match_in_en_and_zh() -> TestResult {
    let en: Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;

    let en_updater = en
        .get("updater")
        .and_then(Value::as_object)
        .ok_or("missing updater section in en-US.json")?;
    let zh_updater = zh
        .get("updater")
        .and_then(Value::as_object)
        .ok_or("missing updater section in zh-CN.json")?;

    let en_keys: BTreeSet<&String> = en_updater.keys().collect();
    let zh_keys: BTreeSet<&String> = zh_updater.keys().collect();
    assert_eq!(en_keys, zh_keys);

    let required = [
        "invalid_url",
        "invalid_public_key",
        "invalid_envelope",
        "envelope_too_large",
        "signature_invalid",
        "unsupported_schema",
        "invalid_manifest",
        "invalid_version",
        "version_downgrade",
        "portable_download_forbidden",
        "invalid_staging_dir",
        "download_too_large",
        "checksum_mismatch",
        "redirect_blocked",
        "tls_error",
        "http_status",
        "network_error",
        "io_error",
    ];
    for key in required {
        let en_text = en_updater
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing updater.{key} in en-US"))?;
        let zh_text = zh_updater
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("missing updater.{key} in zh-CN"))?;
        assert!(!en_text.trim().is_empty());
        assert!(!zh_text.trim().is_empty());
        assert_eq!(
            extract_placeholders(en_text),
            extract_placeholders(zh_text),
            "placeholder mismatch for updater.{key}"
        );
    }
    Ok(())
}
