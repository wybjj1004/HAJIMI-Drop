//! HTTPS + Ed25519 signed update verification and staged installer download.
//!
//! Strictly opt-in: this module performs zero background or startup networking.
//! Network calls occur only when an explicit caller invokes [`check_for_updates`]
//! or [`download_verified_installer`] with an [`HttpsClient`] implementation.

use crate::LocalizedMessage;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read},
    net::IpAddr,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering as AtomicOrdering},
};

/// Current supported update manifest schema version.
pub const UPDATE_MANIFEST_SCHEMA_VERSION: u32 = 1;

/// Hard upper bound for a downloaded signed update envelope (256 KiB).
pub const MAX_ENVELOPE_BYTES: u64 = 256 * 1024;

/// Hard upper bound for a downloaded installer artifact (256 MiB).
pub const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum permitted URL byte length for update endpoints and manifest links.
const MAX_URL_LEN: usize = 4096;

/// Maximum permitted length for `published_at` timestamp metadata.
const MAX_PUBLISHED_AT_LEN: usize = 64;

/// Built-in Ed25519 verifying key (base64-encoded 32-byte compressed Edwards25519 point).
///
/// SECURITY NOTE: This is a nothing-up-my-sleeve placeholder public key derived from a SHA-256
/// digest with no known private key (`SHA-256("HAJIMI-Drop:placeholder-release-key:rotate-before-public-release:0")`).
/// Rotate to the real offline release signing public key before public GA distribution.
/// Automated tests inject ephemeral Ed25519 keypairs directly via `verifying_key_bytes`.
pub const DEFAULT_RELEASE_PUBLIC_KEY_B64: &str = "RbzTJYAdT1/HBA3wpn33HeDEbeZKc46ZbzBz2FlYtaU=";

/// Default HTTPS endpoint for signed update manifests.
///
/// Strictly manual: NEVER contacted on startup or in the background — only when the user
/// explicitly clicks "Check for Updates". Replace with the production release host before GA.
pub const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://updates.hajimi-drop.example/v1/windows-x64.json";

static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Application installation mode governing update behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMode {
    /// Standard installed application: supports verified staged installer download.
    Installed,
    /// Portable installation: verification and metadata display only; self-update download is forbidden.
    Portable,
}

/// Signed release manifest payload verified against an Ed25519 public key before trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateManifest {
    pub schema_version: u32,
    pub version: String,
    pub published_at: String,
    pub installer_url: String,
    pub installer_sha256: String,
    pub portable_url: String,
    pub portable_sha256: String,
    pub notes_url: String,
}

/// Detached-signature wire envelope. `manifest_json` raw bytes are verified with Ed25519
/// strictly BEFORE JSON deserialization of [`UpdateManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedUpdateEnvelope {
    pub manifest_json: String,
    pub signature_base64: String,
}

/// Cryptographically verified update manifest sealed by [`check_for_updates`].
///
/// Deliberately non-`Deserialize` with private fields so no caller outside this module can forge
/// a verified manifest or bypass Ed25519 signature and anti-downgrade verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUpdateManifest {
    manifest: UpdateManifest,
    verified_for_current_version: String,
}

impl VerifiedUpdateManifest {
    pub fn manifest(&self) -> &UpdateManifest {
        &self.manifest
    }

    pub fn verified_for_current_version(&self) -> &str {
        &self.verified_for_current_version
    }
}

/// Result of a manual, cryptographically verified update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub mode: UpdateMode,
    pub update_available: bool,
    pub manifest: Option<UpdateManifest>,
    pub signature_verified: bool,
    #[serde(skip)]
    pub verified: Option<VerifiedUpdateManifest>,
}

/// RAII read-only lock holding a verified staged installer file open without write/delete sharing
/// so no local process can swap or tamper with the installer between verification and launch.
#[derive(Debug)]
pub struct VerifiedStagedLock {
    _file: fs::File,
    path: PathBuf,
}

impl VerifiedStagedLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Verified installer artifact staged inside an isolated temporary directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedInstaller {
    pub version: String,
    pub path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Parsed components of a validated public HTTPS URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpsUrlParts {
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

/// Machine-readable classification of updater failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdaterErrorKind {
    InvalidUrl,
    InvalidPublicKey,
    InvalidEnvelope,
    EnvelopeTooLarge,
    SignatureInvalid,
    UnsupportedSchema,
    InvalidManifest,
    InvalidVersion,
    VersionDowngrade,
    PortableSelfUpdateForbidden,
    InvalidStagingDir,
    DownloadTooLarge,
    ChecksumMismatch,
    RedirectBlocked,
    TlsError,
    HttpStatus,
    NetworkError,
    IoError,
}

/// Structured localized error returned by updater validation, transport, and download operations.
/// Never retains raw OS error prose, credentials, or secrets.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdaterError {
    pub kind: UpdaterErrorKind,
    pub message: LocalizedMessage,
}

impl UpdaterError {
    pub fn new(kind: UpdaterErrorKind, message: LocalizedMessage) -> Self {
        Self { kind, message }
    }

    pub fn invalid_url() -> Self {
        Self::new(
            UpdaterErrorKind::InvalidUrl,
            LocalizedMessage::new("updater.invalid_url"),
        )
    }

    pub fn invalid_public_key() -> Self {
        Self::new(
            UpdaterErrorKind::InvalidPublicKey,
            LocalizedMessage::new("updater.invalid_public_key"),
        )
    }

    pub fn invalid_envelope() -> Self {
        Self::new(
            UpdaterErrorKind::InvalidEnvelope,
            LocalizedMessage::new("updater.invalid_envelope"),
        )
    }

    pub fn envelope_too_large(max_bytes: u64) -> Self {
        let mut msg = LocalizedMessage::new("updater.envelope_too_large");
        msg.params.insert("max_bytes".into(), json!(max_bytes));
        Self::new(UpdaterErrorKind::EnvelopeTooLarge, msg)
    }

    pub fn signature_invalid() -> Self {
        Self::new(
            UpdaterErrorKind::SignatureInvalid,
            LocalizedMessage::new("updater.signature_invalid"),
        )
    }

    pub fn unsupported_schema(actual: u32) -> Self {
        let mut msg = LocalizedMessage::new("updater.unsupported_schema");
        msg.params.insert("actual".into(), json!(actual));
        msg.params
            .insert("expected".into(), json!(UPDATE_MANIFEST_SCHEMA_VERSION));
        Self::new(UpdaterErrorKind::UnsupportedSchema, msg)
    }

    pub fn invalid_manifest() -> Self {
        Self::new(
            UpdaterErrorKind::InvalidManifest,
            LocalizedMessage::new("updater.invalid_manifest"),
        )
    }

    pub fn invalid_version() -> Self {
        Self::new(
            UpdaterErrorKind::InvalidVersion,
            LocalizedMessage::new("updater.invalid_version"),
        )
    }

    pub fn version_downgrade(remote: &str, current: &str) -> Self {
        let mut msg = LocalizedMessage::new("updater.version_downgrade");
        msg.params.insert("remote".into(), json!(remote));
        msg.params.insert("current".into(), json!(current));
        Self::new(UpdaterErrorKind::VersionDowngrade, msg)
    }

    pub fn portable_download_forbidden() -> Self {
        Self::new(
            UpdaterErrorKind::PortableSelfUpdateForbidden,
            LocalizedMessage::new("updater.portable_download_forbidden"),
        )
    }

    pub fn invalid_staging_dir() -> Self {
        Self::new(
            UpdaterErrorKind::InvalidStagingDir,
            LocalizedMessage::new("updater.invalid_staging_dir"),
        )
    }

    pub fn download_too_large(max_bytes: u64) -> Self {
        let mut msg = LocalizedMessage::new("updater.download_too_large");
        msg.params.insert("max_bytes".into(), json!(max_bytes));
        Self::new(UpdaterErrorKind::DownloadTooLarge, msg)
    }

    pub fn checksum_mismatch() -> Self {
        Self::new(
            UpdaterErrorKind::ChecksumMismatch,
            LocalizedMessage::new("updater.checksum_mismatch"),
        )
    }

    pub fn redirect_blocked() -> Self {
        Self::new(
            UpdaterErrorKind::RedirectBlocked,
            LocalizedMessage::new("updater.redirect_blocked"),
        )
    }

    pub fn tls_error() -> Self {
        Self::new(
            UpdaterErrorKind::TlsError,
            LocalizedMessage::new("updater.tls_error"),
        )
    }

    pub fn http_status(status: u16) -> Self {
        let mut msg = LocalizedMessage::new("updater.http_status");
        msg.params.insert("status".into(), json!(status));
        Self::new(UpdaterErrorKind::HttpStatus, msg)
    }

    pub fn network_error() -> Self {
        Self::new(
            UpdaterErrorKind::NetworkError,
            LocalizedMessage::new("updater.network_error"),
        )
    }

    pub fn io_error() -> Self {
        Self::new(
            UpdaterErrorKind::IoError,
            LocalizedMessage::new("updater.io_error"),
        )
    }
}

impl fmt::Display for UpdaterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message.key)
    }
}

impl std::error::Error for UpdaterError {}

/// Object-safe HTTPS transport port implemented by the platform layer (e.g. WinHTTP).
///
/// Implementations MUST enforce TLS 1.2+, certificate/revocation verification, redirect
/// hardening (no HTTPS->HTTP downgrade or private-host redirects), explicit timeouts,
/// and strict byte limits.
pub trait HttpsClient: Send + Sync {
    /// Fetch an HTTPS response body into memory, failing if it exceeds `max_bytes`.
    fn get_bytes_bounded(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, UpdaterError>;

    /// Stream an HTTPS response body to a new file at `destination`, failing and removing
    /// any partial file on transport error or if the payload exceeds `max_bytes`.
    fn download_to_file_bounded(
        &self,
        url: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<u64, UpdaterError>;
}

/// Pre-release identifier per SemVer 2.0.0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreReleaseIdent {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreReleaseIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            // SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence than non-numeric.
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreReleaseIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Strict semantic version (`MAJOR.MINOR.PATCH` with optional `-prerelease`, no `+build` metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<PreReleaseIdent>,
}

impl SemVer {
    /// Parse a strict semantic version string (rejects leading `v`, leading zeros on numeric
    /// identifiers, whitespace, and `+build` metadata ambiguity).
    pub fn parse(input: &str) -> Result<Self, UpdaterError> {
        if input.is_empty() || input.len() > 128 || input.contains('+') {
            return Err(UpdaterError::invalid_version());
        }
        if input
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')))
        {
            return Err(UpdaterError::invalid_version());
        }
        let (core, pre_opt) = match input.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (input, None),
        };
        let mut core_parts = core.split('.');
        let major = parse_strict_u64(
            core_parts
                .next()
                .ok_or_else(UpdaterError::invalid_version)?,
        )?;
        let minor = parse_strict_u64(
            core_parts
                .next()
                .ok_or_else(UpdaterError::invalid_version)?,
        )?;
        let patch = parse_strict_u64(
            core_parts
                .next()
                .ok_or_else(UpdaterError::invalid_version)?,
        )?;
        if core_parts.next().is_some() {
            return Err(UpdaterError::invalid_version());
        }
        let mut prerelease = Vec::new();
        if let Some(pre) = pre_opt {
            if pre.is_empty() {
                return Err(UpdaterError::invalid_version());
            }
            for ident in pre.split('.') {
                if ident.is_empty() {
                    return Err(UpdaterError::invalid_version());
                }
                if ident.bytes().all(|b| b.is_ascii_digit()) {
                    prerelease.push(PreReleaseIdent::Numeric(parse_strict_u64(ident)?));
                } else {
                    prerelease.push(PreReleaseIdent::AlphaNumeric(ident.to_owned()));
                }
            }
        }
        Ok(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                    (true, true) => Ordering::Equal,
                    // Normal release has higher precedence than a pre-release version.
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => self.prerelease.cmp(&other.prerelease),
                },
            )
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.prerelease.is_empty() {
            f.write_str("-")?;
            for (idx, ident) in self.prerelease.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                match ident {
                    PreReleaseIdent::Numeric(n) => write!(f, "{n}")?,
                    PreReleaseIdent::AlphaNumeric(s) => f.write_str(s)?,
                }
            }
        }
        Ok(())
    }
}

fn parse_strict_u64(raw: &str) -> Result<u64, UpdaterError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdaterError::invalid_version());
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return Err(UpdaterError::invalid_version());
    }
    raw.parse::<u64>()
        .map_err(|_| UpdaterError::invalid_version())
}

/// Decodes and validates a standard base64-encoded 32-byte Ed25519 verifying key.
pub fn decode_public_key_b64(encoded: &str) -> Result<[u8; 32], UpdaterError> {
    let raw = BASE64_STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| UpdaterError::invalid_public_key())?;
    let bytes: [u8; 32] = raw
        .try_into()
        .map_err(|_| UpdaterError::invalid_public_key())?;
    let vk = parse_verifying_key(&bytes)?;
    Ok(vk.to_bytes())
}

fn parse_verifying_key(bytes: &[u8; 32]) -> Result<VerifyingKey, UpdaterError> {
    let vk = VerifyingKey::from_bytes(bytes).map_err(|_| UpdaterError::invalid_public_key())?;
    if vk.is_weak() {
        return Err(UpdaterError::invalid_public_key());
    }
    Ok(vk)
}

/// Strictly validates an `https://` URL and splits it into host, port, and path+query.
///
/// Rejects:
/// - Any non-`https://` scheme (`http://`, `file://`, `ftp://`, `javascript:`, etc.)
/// - Control characters, whitespace, backslashes, and authority userinfo (`@`)
/// - IPv6 brackets, raw IPv4/IPv6 literals (including octal/hex/integer IP forms),
///   `localhost`, `*.localhost`, `*.local`, `*.localdomain`, `*.home`, `*.lan`, `*.corp`,
///   `*.localnet`, `*.internal`, `*.arpa`, and single-label hosts
/// - Any port other than `443`
pub fn parse_https_url(url: &str) -> Result<HttpsUrlParts, UpdaterError> {
    if url.is_empty() || url.len() > MAX_URL_LEN {
        return Err(UpdaterError::invalid_url());
    }
    // Enforce printable ASCII (RFC 3986) and reject backslashes / HTML delimiters / BiDi controls.
    if !url
        .bytes()
        .all(|b| (0x21..=0x7E).contains(&b) && !matches!(b, b'\\' | b'"' | b'<' | b'>'))
    {
        return Err(UpdaterError::invalid_url());
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(UpdaterError::invalid_url());
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];

    if authority.is_empty() || authority.contains('@') || authority.contains(['[', ']']) {
        return Err(UpdaterError::invalid_url());
    }

    let (host_raw, port) = match authority.split_once(':') {
        Some((h, p)) => {
            if p.contains(':') || p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(UpdaterError::invalid_url());
            }
            if p.len() > 1 && p.starts_with('0') {
                return Err(UpdaterError::invalid_url());
            }
            let parsed = p.parse::<u16>().map_err(|_| UpdaterError::invalid_url())?;
            if parsed != 443 {
                return Err(UpdaterError::invalid_url());
            }
            (h, parsed)
        }
        None => (authority, 443),
    };

    if !is_valid_public_dns_host(host_raw) {
        return Err(UpdaterError::invalid_url());
    }

    // Strip any `#fragment` before forming the HTTP request target.
    let without_fragment = match tail.split_once('#') {
        Some((before, _)) => before,
        None => tail,
    };
    let path_and_query = if without_fragment.is_empty() {
        "/".to_owned()
    } else if without_fragment.starts_with('/') {
        without_fragment.to_owned()
    } else if without_fragment.starts_with('?') {
        format!("/{without_fragment}")
    } else {
        return Err(UpdaterError::invalid_url());
    };

    Ok(HttpsUrlParts {
        host: host_raw.to_ascii_lowercase(),
        port,
        path_and_query,
    })
}

/// Validates that `url` is a strictly well-formed public `https://` URL.
pub fn validate_https_url(url: &str) -> Result<(), UpdaterError> {
    parse_https_url(url).map(|_| ())
}

fn is_valid_public_dns_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.ends_with('.') || host.starts_with('.') {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    // Reject all raw IPv4/IPv6 literals as well as reserved local/internal hostnames.
    if lower.parse::<IpAddr>().is_ok() {
        return false;
    }
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".localdomain")
        || lower.ends_with(".home")
        || lower.ends_with(".lan")
        || lower.ends_with(".corp")
        || lower.ends_with(".localnet")
        || lower.ends_with(".internal")
        || lower.ends_with(".arpa")
    {
        return false;
    }
    let labels: Vec<&str> = lower.split('.').collect();
    // Require multi-label DNS host (blocks single-label intranet hosts and integer IPs).
    if labels.len() < 2 {
        return false;
    }
    for label in &labels {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
    }
    // Require a valid non-numeric TLD (RFC 1123 / RFC 3696), which also blocks
    // dotted-decimal, octal, and hex-encoded IPv4 literals (e.g. 0177.0.0.1, 0x7f.0.0.1).
    let Some(tld) = labels.last() else {
        return false;
    };
    if tld.len() < 2 {
        return false;
    }
    let is_alpha_tld = tld.bytes().all(|b| b.is_ascii_lowercase());
    let is_punycode_tld = tld.starts_with("xn--") && tld.len() > 4;
    is_alpha_tld || is_punycode_tld
}

/// Parses a 64-character hexadecimal SHA-256 string into 32 raw bytes.
pub fn parse_sha256_hex(raw: &str) -> Result<[u8; 32], UpdaterError> {
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return Err(UpdaterError::invalid_manifest());
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = decode_hex_nibble(bytes[i * 2]).ok_or_else(UpdaterError::invalid_manifest)?;
        let lo = decode_hex_nibble(bytes[i * 2 + 1]).ok_or_else(UpdaterError::invalid_manifest)?;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_hex_lower(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Deserialize)]
struct SchemaVersionProbe {
    schema_version: u32,
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn validate_manifest_fields(manifest: &UpdateManifest) -> Result<(), UpdaterError> {
    if manifest.schema_version != UPDATE_MANIFEST_SCHEMA_VERSION {
        return Err(UpdaterError::unsupported_schema(manifest.schema_version));
    }
    let _ = SemVer::parse(&manifest.version)?;
    let published = manifest.published_at.as_str();
    if published.is_empty()
        || published.len() > MAX_PUBLISHED_AT_LEN
        || published != published.trim()
        || published
            .chars()
            .any(|c| c.is_control() || is_bidi_control(c))
    {
        return Err(UpdaterError::invalid_manifest());
    }
    validate_https_url(&manifest.installer_url)?;
    validate_https_url(&manifest.portable_url)?;
    validate_https_url(&manifest.notes_url)?;
    let _ = parse_sha256_hex(&manifest.installer_sha256)?;
    let _ = parse_sha256_hex(&manifest.portable_sha256)?;
    Ok(())
}

/// Signs `manifest` into a detached Ed25519 [`SignedUpdateEnvelope`] JSON payload using
/// `signing_seed`, returning `(envelope_bytes, verifying_key_bytes)`.
///
/// This helper NEVER constructs [`VerifiedUpdateManifest`]; callers MUST still verify the
/// signed envelope via [`check_for_updates`].
pub fn sign_manifest_envelope(
    manifest: &UpdateManifest,
    signing_seed: &[u8; 32],
) -> Result<(Vec<u8>, [u8; 32]), UpdaterError> {
    let signing_key = SigningKey::from_bytes(signing_seed);
    let verifying_key_bytes = signing_key.verifying_key().to_bytes();
    let _ = parse_verifying_key(&verifying_key_bytes)?;
    let manifest_json =
        serde_json::to_string(manifest).map_err(|_| UpdaterError::invalid_manifest())?;
    let signature = signing_key.sign(manifest_json.as_bytes());
    let envelope = SignedUpdateEnvelope {
        manifest_json,
        signature_base64: BASE64_STANDARD.encode(signature.to_bytes()),
    };
    let bytes = serde_json::to_vec(&envelope).map_err(|_| UpdaterError::invalid_envelope())?;
    Ok((bytes, verifying_key_bytes))
}

/// Verifies a detached Ed25519 [`SignedUpdateEnvelope`] strictly BEFORE parsing its
/// embedded [`UpdateManifest`], then validates schema version, SemVer, HTTPS URLs, and SHA-256s.
pub fn verify_signed_envelope(
    envelope_bytes: &[u8],
    verifying_key_bytes: &[u8; 32],
) -> Result<UpdateManifest, UpdaterError> {
    if envelope_bytes.len() as u64 > MAX_ENVELOPE_BYTES {
        return Err(UpdaterError::envelope_too_large(MAX_ENVELOPE_BYTES));
    }
    let verifying_key = parse_verifying_key(verifying_key_bytes)?;
    let envelope: SignedUpdateEnvelope =
        serde_json::from_slice(envelope_bytes).map_err(|_| UpdaterError::invalid_envelope())?;

    let sig_raw = BASE64_STANDARD
        .decode(envelope.signature_base64.as_bytes())
        .map_err(|_| UpdaterError::signature_invalid())?;
    let sig_bytes: [u8; 64] = sig_raw
        .try_into()
        .map_err(|_| UpdaterError::signature_invalid())?;
    let signature = Signature::from_bytes(&sig_bytes);

    // Strictly verify raw manifest_json bytes (anti-malleability) BEFORE parsing untrusted JSON.
    verifying_key
        .verify_strict(envelope.manifest_json.as_bytes(), &signature)
        .map_err(|_| UpdaterError::signature_invalid())?;

    // Probe schema_version first so future schema versions with new fields produce UnsupportedSchema.
    if let Ok(probe) = serde_json::from_str::<SchemaVersionProbe>(&envelope.manifest_json) {
        if probe.schema_version != UPDATE_MANIFEST_SCHEMA_VERSION {
            return Err(UpdaterError::unsupported_schema(probe.schema_version));
        }
    }

    let manifest: UpdateManifest = serde_json::from_str(&envelope.manifest_json)
        .map_err(|_| UpdaterError::invalid_manifest())?;
    validate_manifest_fields(&manifest)?;
    Ok(manifest)
}

/// Performs an explicit, user-triggered HTTPS update check against `manifest_url`,
/// verifies the Ed25519 signature, rejects version downgrades, and returns verified metadata.
pub fn check_for_updates(
    client: &dyn HttpsClient,
    manifest_url: &str,
    current_version: &str,
    mode: UpdateMode,
    verifying_key_bytes: &[u8; 32],
) -> Result<UpdateCheckResult, UpdaterError> {
    let local_version = SemVer::parse(current_version)?;
    let _ = parse_verifying_key(verifying_key_bytes)?;
    validate_https_url(manifest_url)?;

    let envelope_bytes = client.get_bytes_bounded(manifest_url, MAX_ENVELOPE_BYTES)?;
    let manifest = verify_signed_envelope(&envelope_bytes, verifying_key_bytes)?;
    let remote_version = SemVer::parse(&manifest.version)?;

    match remote_version.cmp(&local_version) {
        Ordering::Less => Err(UpdaterError::version_downgrade(
            &manifest.version,
            current_version,
        )),
        Ordering::Equal => Ok(UpdateCheckResult {
            current_version: current_version.to_owned(),
            mode,
            update_available: false,
            manifest: None,
            signature_verified: true,
            verified: None,
        }),
        Ordering::Greater => {
            let verified = VerifiedUpdateManifest {
                manifest: manifest.clone(),
                verified_for_current_version: current_version.to_owned(),
            };
            Ok(UpdateCheckResult {
                current_version: current_version.to_owned(),
                mode,
                update_available: true,
                manifest: Some(manifest),
                signature_verified: true,
                verified: Some(verified),
            })
        }
    }
}

/// Downloads and verifies the installer referenced by a cryptographically verified
/// [`VerifiedUpdateManifest`] into an isolated `staging_dir`.
///
/// - In [`UpdateMode::Portable`], immediately refuses without contacting the network or disk.
/// - In [`UpdateMode::Installed`], downloads to a unique temporary file with CSPRNG entropy,
///   enforces [`MAX_ARTIFACT_BYTES`], verifies the SHA-256 digest, publishes without replacing
///   existing files, and immediately deletes the temporary file on any download or checksum failure.
pub fn download_verified_installer(
    client: &dyn HttpsClient,
    verified_manifest: &VerifiedUpdateManifest,
    mode: UpdateMode,
    staging_dir: &Path,
) -> Result<VerifiedInstaller, UpdaterError> {
    download_verified_installer_with_limit(
        client,
        verified_manifest,
        mode,
        staging_dir,
        MAX_ARTIFACT_BYTES,
    )
}

/// Same as [`download_verified_installer`] with a caller-supplied artifact byte cap clamped to
/// [`MAX_ARTIFACT_BYTES`].
pub fn download_verified_installer_with_limit(
    client: &dyn HttpsClient,
    verified_manifest: &VerifiedUpdateManifest,
    mode: UpdateMode,
    staging_dir: &Path,
    max_bytes: u64,
) -> Result<VerifiedInstaller, UpdaterError> {
    if mode == UpdateMode::Portable {
        return Err(UpdaterError::portable_download_forbidden());
    }
    let manifest = verified_manifest.manifest();
    let effective_limit = max_bytes.min(MAX_ARTIFACT_BYTES);
    validate_manifest_fields(manifest)?;
    let expected_digest = parse_sha256_hex(&manifest.installer_sha256)?;
    validate_and_prepare_staging_dir(staging_dir)?;

    let pid = std::process::id();
    let seq = DOWNLOAD_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let mut entropy = [0u8; 8];
    getrandom::fill(&mut entropy).map_err(|_| UpdaterError::io_error())?;
    let rand_u64 = u64::from_le_bytes(entropy);
    let base_name = format!(
        "hajimi-update-{}-{pid}-{seq}-{rand_u64:016x}",
        manifest.version
    );
    let temp_path = staging_dir.join(format!("{base_name}.exe.part"));
    let final_path = staging_dir.join(format!("{base_name}.exe"));

    if !is_absent(&temp_path)? || !is_absent(&final_path)? {
        return Err(UpdaterError::io_error());
    }

    let mut temp_guard = TempFileGuard::new(temp_path.clone());
    let reported_bytes =
        client.download_to_file_bounded(&manifest.installer_url, &temp_path, effective_limit)?;
    if reported_bytes > effective_limit {
        return Err(UpdaterError::download_too_large(effective_limit));
    }

    let (actual_digest, actual_bytes) = hash_regular_file_bounded(&temp_path, effective_limit)?;
    if actual_bytes > effective_limit {
        return Err(UpdaterError::download_too_large(effective_limit));
    }
    if actual_bytes != reported_bytes || !ct_eq_32(&actual_digest, &expected_digest) {
        return Err(UpdaterError::checksum_mismatch());
    }

    // Re-verify staging dir and publish atomically without clobbering any raced file.
    verify_existing_dir_non_reparse(staging_dir)?;
    if !is_absent(&final_path)? {
        return Err(UpdaterError::io_error());
    }
    publish_file_noreplace(&temp_path, &final_path)?;
    temp_guard.disarm();

    Ok(VerifiedInstaller {
        version: manifest.version.clone(),
        path: final_path,
        sha256: encode_hex_lower(&actual_digest),
        size_bytes: actual_bytes,
    })
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn is_absent(path: &Path) -> Result<bool, UpdaterError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(_) => Err(UpdaterError::io_error()),
    }
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn is_unsafe_staging_path(path: &Path) -> bool {
    let raw = path.as_os_str();
    if raw.is_empty() || !path.is_absolute() {
        return true;
    }
    if path
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return true;
    }
    let text = raw.to_string_lossy();
    if text.contains('\0') {
        return true;
    }
    let bytes = text.as_bytes();
    let is_sep = |b: u8| b == b'\\' || b == b'/';
    if bytes.len() >= 2 && is_sep(bytes[0]) && is_sep(bytes[1]) {
        return true;
    }
    if bytes.len() >= 4
        && is_sep(bytes[0])
        && bytes[1] == b'?'
        && bytes[2] == b'?'
        && is_sep(bytes[3])
    {
        return true;
    }
    false
}

fn verify_existing_dir_non_reparse(dir: &Path) -> Result<(), UpdaterError> {
    let meta = fs::symlink_metadata(dir).map_err(|_| UpdaterError::invalid_staging_dir())?;
    if !meta.is_dir() || is_reparse_or_symlink(&meta) {
        return Err(UpdaterError::invalid_staging_dir());
    }
    Ok(())
}

fn validate_and_prepare_staging_dir(staging_dir: &Path) -> Result<(), UpdaterError> {
    if is_unsafe_staging_path(staging_dir) {
        return Err(UpdaterError::invalid_staging_dir());
    }
    // Check all existing non-root ancestors for symlinks/reparse points.
    for ancestor in staging_dir.ancestors().skip(1) {
        if ancestor.parent().is_none() {
            continue;
        }
        verify_existing_dir_non_reparse(ancestor)?;
    }
    match fs::symlink_metadata(staging_dir) {
        Ok(meta) => {
            if !meta.is_dir() || is_reparse_or_symlink(&meta) {
                return Err(UpdaterError::invalid_staging_dir());
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let parent = staging_dir
                .parent()
                .ok_or_else(UpdaterError::invalid_staging_dir)?;
            verify_existing_dir_non_reparse(parent)?;
            fs::create_dir(staging_dir).map_err(|_| UpdaterError::invalid_staging_dir())?;
            verify_existing_dir_non_reparse(staging_dir)
        }
        Err(_) => Err(UpdaterError::invalid_staging_dir()),
    }
}

/// Re-verifies a previously staged installer on disk inside `staging_dir` before launch:
/// validates non-reparse staging directory, confirms `staged_path` is a direct child regular
/// file inside `staging_dir`, and verifies its SHA-256 digest matches `expected_sha256_hex`
/// in constant time within [`MAX_ARTIFACT_BYTES`].
pub fn verify_staged_installer_file(
    staging_dir: &Path,
    staged_path: &Path,
    expected_sha256_hex: &str,
) -> Result<(), UpdaterError> {
    lock_and_verify_staged_installer_file(staging_dir, staged_path, expected_sha256_hex).map(|_| ())
}

/// Opens a staged installer with read-only sharing (denying concurrent write/delete on Windows),
/// verifies its canonical final path matches the non-reparse `staging_dir` child and its SHA-256
/// digest matches `expected_sha256_hex` via that exact open handle, and returns a RAII
/// [`VerifiedStagedLock`] keeping the handle alive across launcher execution.
pub fn lock_and_verify_staged_installer_file(
    staging_dir: &Path,
    staged_path: &Path,
    expected_sha256_hex: &str,
) -> Result<VerifiedStagedLock, UpdaterError> {
    if is_unsafe_staging_path(staging_dir) || is_unsafe_staging_path(staged_path) {
        return Err(UpdaterError::invalid_staging_dir());
    }
    for ancestor in staging_dir.ancestors() {
        if ancestor.parent().is_none() {
            continue;
        }
        verify_existing_dir_non_reparse(ancestor)?;
    }
    if staged_path.parent() != Some(staging_dir) {
        return Err(UpdaterError::invalid_staging_dir());
    }
    let Some(file_name) = staged_path.file_name().and_then(|n| n.to_str()) else {
        return Err(UpdaterError::invalid_staging_dir());
    };
    if file_name.is_empty() || file_name.contains(['\\', '/']) {
        return Err(UpdaterError::invalid_staging_dir());
    }

    let expected_digest = parse_sha256_hex(expected_sha256_hex)?;

    #[cfg(windows)]
    let (dir_handle, canonical_dir) = {
        let dh = win32_fs::open_dir_no_follow(staging_dir)?;
        let dir_final = win32_fs::final_path_by_handle(&dh)?;
        let dir_dos = strip_local_verbatim_prefix(&dir_final)?;
        for ancestor in Path::new(dir_dos).ancestors() {
            if ancestor.parent().is_none() {
                continue;
            }
            verify_existing_dir_non_reparse(ancestor)?;
        }
        (dh, dir_final)
    };

    let link_meta = fs::symlink_metadata(staged_path).map_err(|_| UpdaterError::io_error())?;
    if !link_meta.is_file() || is_reparse_or_symlink(&link_meta) {
        return Err(UpdaterError::io_error());
    }
    if link_meta.len() > MAX_ARTIFACT_BYTES {
        return Err(UpdaterError::download_too_large(MAX_ARTIFACT_BYTES));
    }

    let mut file = open_regular_file_read_locked(staged_path, MAX_ARTIFACT_BYTES)?;

    #[cfg(windows)]
    {
        let file_final = win32_fs::final_path_by_handle(&file)?;
        let expected_final = format!("{}\\{file_name}", canonical_dir.trim_end_matches('\\'));
        if file_final.to_lowercase() != expected_final.to_lowercase() {
            return Err(UpdaterError::invalid_staging_dir());
        }
        // Confirm staging_dir itself has not been moved/swapped while opening `staged_path`.
        let dir_final_after = win32_fs::final_path_by_handle(&dir_handle)?;
        if dir_final_after.to_lowercase() != canonical_dir.to_lowercase() {
            return Err(UpdaterError::invalid_staging_dir());
        }
        for ancestor in staging_dir.ancestors() {
            if ancestor.parent().is_none() {
                continue;
            }
            verify_existing_dir_non_reparse(ancestor)?;
        }
    }

    let (actual_digest, _) = hash_open_file_bounded(&mut file, MAX_ARTIFACT_BYTES)?;
    if !ct_eq_32(&actual_digest, &expected_digest) {
        return Err(UpdaterError::checksum_mismatch());
    }

    Ok(VerifiedStagedLock {
        _file: file,
        path: staged_path.to_path_buf(),
    })
}

#[cfg(windows)]
fn strip_local_verbatim_prefix(final_path: &str) -> Result<&str, UpdaterError> {
    let Some(stripped) = final_path.strip_prefix(r"\\?\") else {
        return Err(UpdaterError::invalid_staging_dir());
    };
    let bytes = stripped.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err(UpdaterError::invalid_staging_dir());
    }
    Ok(stripped)
}

fn open_regular_file_read_locked(path: &Path, max_bytes: u64) -> Result<fs::File, UpdaterError> {
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        open.share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = open.open(path).map_err(|_| UpdaterError::io_error())?;
    let handle_meta = file.metadata().map_err(|_| UpdaterError::io_error())?;
    if !handle_meta.is_file() || is_reparse_or_symlink(&handle_meta) {
        return Err(UpdaterError::io_error());
    }
    if handle_meta.len() > max_bytes {
        return Err(UpdaterError::download_too_large(max_bytes));
    }
    Ok(file)
}

fn hash_open_file_bounded(
    file: &mut fs::File,
    max_bytes: u64,
) -> Result<([u8; 32], u64), UpdaterError> {
    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|_| UpdaterError::io_error())?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| UpdaterError::download_too_large(max_bytes))?;
        if total > max_bytes {
            return Err(UpdaterError::download_too_large(max_bytes));
        }
        hasher.update(&buf[..n]);
    }
    Ok((hasher.finalize().into(), total))
}

fn hash_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<([u8; 32], u64), UpdaterError> {
    let link_meta = fs::symlink_metadata(path).map_err(|_| UpdaterError::io_error())?;
    if !link_meta.is_file() || is_reparse_or_symlink(&link_meta) {
        return Err(UpdaterError::io_error());
    }
    if link_meta.len() > max_bytes {
        return Err(UpdaterError::download_too_large(max_bytes));
    }

    let mut file = open_regular_file_read_locked(path, max_bytes)?;
    hash_open_file_bounded(&mut file, max_bytes)
}

/// Publishes `from` to `to` without replacing any existing destination file.
fn publish_file_noreplace(from: &Path, to: &Path) -> Result<(), UpdaterError> {
    #[cfg(windows)]
    {
        win32_fs::move_file_noreplace(from, to)
    }
    #[cfg(not(windows))]
    {
        fs::hard_link(from, to).map_err(|_| UpdaterError::io_error())?;
        let _ = fs::remove_file(from);
        Ok(())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win32_fs {
    use super::{is_reparse_or_symlink, UpdaterError};
    use std::{
        ffi::c_void,
        fs::{File, OpenOptions},
        os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
        path::Path,
    };

    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;
    const VOLUME_NAME_DOS: u32 = 0x0;
    const MAX_FINAL_PATH_UTF16: usize = 32_768;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;

        fn GetFinalPathNameByHandleW(
            h_file: *mut c_void,
            lpsz_file_path: *mut u16,
            cch_file_path: u32,
            dw_flags: u32,
        ) -> u32;
    }

    fn wide_path(path: &Path) -> Result<Vec<u16>, UpdaterError> {
        let mut units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.is_empty() || units.contains(&0) {
            return Err(UpdaterError::io_error());
        }
        units.push(0);
        Ok(units)
    }

    pub(super) fn move_file_noreplace(from: &Path, to: &Path) -> Result<(), UpdaterError> {
        let from_w = wide_path(from)?;
        let to_w = wide_path(to)?;
        // SAFETY: both UTF-16 buffers are NUL-terminated and live for the synchronous call;
        // MOVEFILE_REPLACE_EXISTING is intentionally omitted so existing destinations are never clobbered.
        let ok = unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), MOVEFILE_WRITE_THROUGH) };
        if ok == 0 {
            Err(UpdaterError::io_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn open_dir_no_follow(dir: &Path) -> Result<File, UpdaterError> {
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_SHARE_ALL: u32 = 0x0000_0007;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)
            .map_err(|_| UpdaterError::invalid_staging_dir())?;
        let meta = file
            .metadata()
            .map_err(|_| UpdaterError::invalid_staging_dir())?;
        if !meta.is_dir() || is_reparse_or_symlink(&meta) {
            return Err(UpdaterError::invalid_staging_dir());
        }
        Ok(file)
    }

    pub(super) fn final_path_by_handle(file: &File) -> Result<String, UpdaterError> {
        let raw_handle = file.as_raw_handle();
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: `raw_handle` is a live File handle owned by `file`; `buf` is writable for `buf.len()` u16s.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    raw_handle,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    VOLUME_NAME_DOS,
                )
            } as usize;
            if len == 0 {
                return Err(UpdaterError::invalid_staging_dir());
            }
            if len < buf.len() {
                return String::from_utf16(&buf[..len])
                    .map_err(|_| UpdaterError::invalid_staging_dir());
            }
            if len > MAX_FINAL_PATH_UTF16 {
                return Err(UpdaterError::invalid_staging_dir());
            }
            buf.resize(len + 1, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn publish_file_noreplace_never_clobbers_existing_destination() {
        let dir = std::env::temp_dir().join(format!(
            "hajimi-s5r2-noreplace-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::create_dir(&dir);
        let src = dir.join("staged.exe.part");
        let dst = dir.join("staged.exe");
        let _ = fs::write(&src, b"new-payload");
        let _ = fs::write(&dst, b"existing-victim");

        let err = publish_file_noreplace(&src, &dst).err();
        assert_eq!(err.map(|e| e.kind), Some(UpdaterErrorKind::IoError));
        assert_eq!(
            fs::read(&dst).ok().as_deref(),
            Some(b"existing-victim".as_slice())
        );
        assert_eq!(
            fs::read(&src).ok().as_deref(),
            Some(b"new-payload".as_slice())
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
