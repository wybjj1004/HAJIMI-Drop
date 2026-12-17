//! HTTPS + Ed25519 signed update verification and staged installer download.
//!
//! Strictly opt-in: this module performs zero background or startup networking.
//! Network calls occur only when an explicit caller invokes [`check_for_updates`]
//! or [`download_verified_installer`] with an [`HttpsClient`] implementation.

use crate::LocalizedMessage;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use ed25519_dalek::{Signature, VerifyingKey};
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

/// Result of a manual, cryptographically verified update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub mode: UpdateMode,
    pub update_available: bool,
    pub manifest: Option<UpdateManifest>,
    pub signature_verified: bool,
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
///   `localhost`, `*.localhost`, `*.local`, `*.internal`, `*.arpa`, and single-label hosts
/// - Invalid or zero ports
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
            if parsed == 0 {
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

fn validate_manifest_fields(manifest: &UpdateManifest) -> Result<(), UpdaterError> {
    if manifest.schema_version != UPDATE_MANIFEST_SCHEMA_VERSION {
        return Err(UpdaterError::unsupported_schema(manifest.schema_version));
    }
    let _ = SemVer::parse(&manifest.version)?;
    let published = manifest.published_at.trim();
    if published.is_empty()
        || published.len() > MAX_PUBLISHED_AT_LEN
        || published.chars().any(|c| c.is_control())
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
        }),
        Ordering::Greater => Ok(UpdateCheckResult {
            current_version: current_version.to_owned(),
            mode,
            update_available: true,
            manifest: Some(manifest),
            signature_verified: true,
        }),
    }
}

/// Downloads and verifies the installer referenced by a previously verified [`UpdateManifest`]
/// into an isolated `staging_dir`.
///
/// - In [`UpdateMode::Portable`], immediately refuses without contacting the network or disk.
/// - In [`UpdateMode::Installed`], downloads to a unique temporary file, enforces
///   [`MAX_ARTIFACT_BYTES`], verifies the SHA-256 digest, and immediately deletes the temporary
///   file on any download or checksum failure.
pub fn download_verified_installer(
    client: &dyn HttpsClient,
    manifest: &UpdateManifest,
    mode: UpdateMode,
    staging_dir: &Path,
) -> Result<VerifiedInstaller, UpdaterError> {
    download_verified_installer_with_limit(client, manifest, mode, staging_dir, MAX_ARTIFACT_BYTES)
}

/// Same as [`download_verified_installer`] with a caller-supplied artifact byte cap clamped to
/// [`MAX_ARTIFACT_BYTES`].
pub fn download_verified_installer_with_limit(
    client: &dyn HttpsClient,
    manifest: &UpdateManifest,
    mode: UpdateMode,
    staging_dir: &Path,
    max_bytes: u64,
) -> Result<VerifiedInstaller, UpdaterError> {
    if mode == UpdateMode::Portable {
        return Err(UpdaterError::portable_download_forbidden());
    }
    let effective_limit = max_bytes.min(MAX_ARTIFACT_BYTES);
    validate_manifest_fields(manifest)?;
    let expected_digest = parse_sha256_hex(&manifest.installer_sha256)?;
    validate_and_prepare_staging_dir(staging_dir)?;

    let pid = std::process::id();
    let seq = DOWNLOAD_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let base_name = format!("hajimi-update-{}-{pid}-{seq}", manifest.version);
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
    if actual_bytes != reported_bytes || !ct_eq_32(&actual_digest, &expected_digest) {
        return Err(UpdaterError::checksum_mismatch());
    }

    // Re-verify staging dir and absence of final_path right before publishing.
    verify_existing_dir_non_reparse(staging_dir)?;
    if !is_absent(&final_path)? {
        return Err(UpdaterError::io_error());
    }
    fs::rename(&temp_path, &final_path).map_err(|_| UpdaterError::io_error())?;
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
    let expected_digest = parse_sha256_hex(expected_sha256_hex)?;
    let (actual_digest, _) = hash_regular_file_bounded(staged_path, MAX_ARTIFACT_BYTES)?;
    if !ct_eq_32(&actual_digest, &expected_digest) {
        return Err(UpdaterError::checksum_mismatch());
    }
    Ok(())
}

fn hash_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<([u8; 32], u64), UpdaterError> {
    let link_meta = fs::symlink_metadata(path).map_err(|_| UpdaterError::io_error())?;
    if !link_meta.is_file() || is_reparse_or_symlink(&link_meta) {
        return Err(UpdaterError::io_error());
    }
    if link_meta.len() > max_bytes {
        return Err(UpdaterError::download_too_large(max_bytes));
    }

    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        open.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut file = open.open(path).map_err(|_| UpdaterError::io_error())?;
    let handle_meta = file.metadata().map_err(|_| UpdaterError::io_error())?;
    if !handle_meta.is_file() || is_reparse_or_symlink(&handle_meta) {
        return Err(UpdaterError::io_error());
    }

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
