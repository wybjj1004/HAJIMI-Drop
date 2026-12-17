//! Native Windows WinHTTP HTTPS transport for the opt-in signed updater.
//!
//! Enforces TLS 1.2+, certificate & revocation validation (never ignoring SSL errors),
//! explicit timeouts, system proxy support, manual redirect verification (blocking
//! HTTPS->HTTP downgrades and private/non-public hosts), and hard byte caps.
#![allow(unsafe_code)] // FFI is confined to WinHTTP; every handle is owned by an RAII Drop guard.

use crate::is_unsafe_external_path;
use hajimi_core::updater::{
    parse_https_url, validate_https_url, HttpsClient, HttpsUrlParts, UpdaterError,
};
use std::{
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::Write,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};
use windows::{
    core::{w, Error as WinError, PCWSTR},
    Win32::{
        Foundation::{GetLastError, ERROR_INSUFFICIENT_BUFFER},
        Networking::WinHttp::{
            WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
            WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
            WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
            ERROR_WINHTTP_HEADER_NOT_FOUND, ERROR_WINHTTP_SECURE_CERT_CN_INVALID,
            ERROR_WINHTTP_SECURE_CERT_DATE_INVALID, ERROR_WINHTTP_SECURE_CERT_REVOKED,
            ERROR_WINHTTP_SECURE_CERT_REV_FAILED, ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE,
            ERROR_WINHTTP_SECURE_CHANNEL_ERROR, ERROR_WINHTTP_SECURE_FAILURE,
            ERROR_WINHTTP_SECURE_FAILURE_PROXY, ERROR_WINHTTP_SECURE_INVALID_CA,
            ERROR_WINHTTP_SECURE_INVALID_CERT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_DISABLE_COOKIES,
            WINHTTP_ENABLE_SSL_REVOCATION, WINHTTP_FLAG_SECURE,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
            WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_ENABLE_FEATURE,
            WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
            WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_QUERY_CONTENT_LENGTH,
            WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
        },
    },
};

const DEFAULT_USER_AGENT: &str = "HAJIMI-Drop-Updater/1.0";
const DEFAULT_RESOLVE_TIMEOUT_MS: i32 = 10_000;
const DEFAULT_CONNECT_TIMEOUT_MS: i32 = 10_000;
const DEFAULT_SEND_TIMEOUT_MS: i32 = 15_000;
const DEFAULT_RECEIVE_TIMEOUT_MS: i32 = 30_000;
const DEFAULT_MAX_REDIRECTS: usize = 5;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const FILE_ATTRIBUTE_REPARSE_POINT_MASK: u32 = 0x0000_0400;
const FILE_FLAG_OPEN_REPARSE_POINT_MASK: u32 = 0x0020_0000;

/// Native WinHTTP HTTPS client implementing [`HttpsClient`].
#[derive(Debug, Clone)]
pub struct WindowsHttpsClient {
    user_agent: String,
    resolve_timeout_ms: i32,
    connect_timeout_ms: i32,
    send_timeout_ms: i32,
    receive_timeout_ms: i32,
    max_redirects: usize,
}

impl Default for WindowsHttpsClient {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsHttpsClient {
    /// Creates a hardened WinHTTP client with conservative timeouts and max 5 verified redirects.
    pub fn new() -> Self {
        Self {
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            resolve_timeout_ms: DEFAULT_RESOLVE_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            send_timeout_ms: DEFAULT_SEND_TIMEOUT_MS,
            receive_timeout_ms: DEFAULT_RECEIVE_TIMEOUT_MS,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }

    /// Initializes and immediately closes a hardened WinHTTP session (TLS 1.2+, timeouts,
    /// automatic redirect disabled) without opening any network connection. Useful for
    /// offline smoke verification on Windows.
    pub fn verify_session_initialization(&self) -> Result<(), UpdaterError> {
        let _session = self.open_session()?;
        Ok(())
    }

    fn open_session(&self) -> Result<HInternet, UpdaterError> {
        let ua = wide_str(&self.user_agent)?;
        // SAFETY: `ua` is NUL-terminated UTF-16; proxy pointers are null so WinHTTP resolves
        // system proxy settings automatically without reading untrusted input.
        let raw = unsafe {
            let primary = WinHttpOpen(
                PCWSTR(ua.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if !primary.is_null() {
                primary
            } else {
                WinHttpOpen(
                    PCWSTR(ua.as_ptr()),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                )
            }
        };
        let session = HInternet::new(raw).ok_or_else(map_last_winhttp_error)?;

        // SAFETY: `session` is a valid WinHTTP session handle owned for this scope.
        unsafe {
            WinHttpSetTimeouts(
                session.as_raw(),
                self.resolve_timeout_ms,
                self.connect_timeout_ms,
                self.send_timeout_ms,
                self.receive_timeout_ms,
            )
        }
        .map_err(map_win_error)?;

        let (preferred_tls, fallback_tls) = tls_protocol_flags();
        let preferred_bytes = preferred_tls.to_ne_bytes();
        // SAFETY: `session` is valid; option buffer holds a `u32` bitmask of TLS 1.2+ protocols.
        let tls_set = unsafe {
            WinHttpSetOption(
                Some(session.as_raw()),
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                Some(&preferred_bytes),
            )
        };
        if tls_set.is_err() {
            let fallback_bytes = fallback_tls.to_ne_bytes();
            // SAFETY: `session` is valid; fallback restricts exclusively to TLS 1.2.
            unsafe {
                WinHttpSetOption(
                    Some(session.as_raw()),
                    WINHTTP_OPTION_SECURE_PROTOCOLS,
                    Some(&fallback_bytes),
                )
            }
            .map_err(|_| UpdaterError::tls_error())?;
        }

        let never_redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        // SAFETY: `session` is valid; option buffer holds a `u32` redirect policy constant.
        unsafe {
            WinHttpSetOption(
                Some(session.as_raw()),
                WINHTTP_OPTION_REDIRECT_POLICY,
                Some(&never_redirect),
            )
        }
        .map_err(map_win_error)?;

        Ok(session)
    }

    fn execute_get<F>(
        &self,
        url: &str,
        max_bytes: u64,
        mut on_response_ready: F,
    ) -> Result<u64, UpdaterError>
    where
        F: FnMut(&HInternet, Option<u64>, u64) -> Result<u64, UpdaterError>,
    {
        let mut current_url = url.to_owned();
        let mut parts = parse_https_parts(&current_url)?;
        let session = self.open_session()?;

        for redirect_step in 0..=self.max_redirects {
            let host_wide = wide_str(&parts.host)?;
            let path_wide = wide_str(&parts.path_and_query)?;

            // SAFETY: `session` is live; `host_wide` is NUL-terminated UTF-16.
            let conn = HInternet::new(unsafe {
                WinHttpConnect(session.as_raw(), PCWSTR(host_wide.as_ptr()), parts.port, 0)
            })
            .ok_or_else(map_last_winhttp_error)?;

            // SAFETY: `conn` is live; verb & object path are NUL-terminated UTF-16;
            // `WINHTTP_FLAG_SECURE` forces TLS on every hop.
            let req = HInternet::new(unsafe {
                WinHttpOpenRequest(
                    conn.as_raw(),
                    w!("GET"),
                    PCWSTR(path_wide.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            })
            .ok_or_else(map_last_winhttp_error)?;

            // Enforce SSL certificate revocation checks (never set SECURITY_FLAG_IGNORE_*).
            let revocation = WINHTTP_ENABLE_SSL_REVOCATION.to_ne_bytes();
            // SAFETY: `req` is a valid request handle; buffer holds a `u32` feature mask.
            unsafe {
                WinHttpSetOption(
                    Some(req.as_raw()),
                    WINHTTP_OPTION_ENABLE_FEATURE,
                    Some(&revocation),
                )
            }
            .map_err(|_| UpdaterError::tls_error())?;

            // Disable automatic redirects at request level too; we verify every Location hop.
            let never_redirect = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
            // SAFETY: `req` is a valid request handle; buffer holds a `u32` redirect policy.
            unsafe {
                WinHttpSetOption(
                    Some(req.as_raw()),
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    Some(&never_redirect),
                )
            }
            .map_err(map_win_error)?;

            // Disable cookies for stateless, privacy-preserving update requests.
            let disable_cookies = WINHTTP_DISABLE_COOKIES.to_ne_bytes();
            // SAFETY: `req` is a valid request handle; buffer holds a `u32` disable flag.
            let _ = unsafe {
                WinHttpSetOption(
                    Some(req.as_raw()),
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    Some(&disable_cookies),
                )
            };

            // SAFETY: `req` is a valid request handle; no request body is sent.
            unsafe { WinHttpSendRequest(req.as_raw(), None, None, 0, 0, 0) }
                .map_err(map_win_error)?;
            // SAFETY: `req` has been sent; reserved pointer must be null.
            unsafe { WinHttpReceiveResponse(req.as_raw(), std::ptr::null_mut()) }
                .map_err(map_win_error)?;

            let status = query_status_code(&req)?;
            if is_redirect_status(status) {
                if redirect_step == self.max_redirects {
                    return Err(UpdaterError::redirect_blocked());
                }
                let Some(location) = query_header_string(&req, WINHTTP_QUERY_LOCATION)? else {
                    return Err(UpdaterError::redirect_blocked());
                };
                let next_url = resolve_redirect_url(&current_url, &location)?;
                parts = parse_https_parts(&next_url)?;
                current_url = next_url;
                continue;
            }

            if status != 200 {
                return Err(UpdaterError::http_status(status));
            }

            let content_length = query_content_length(&req)?;
            validate_content_length(content_length, max_bytes)?;
            return on_response_ready(&req, content_length, max_bytes);
        }

        Err(UpdaterError::redirect_blocked())
    }
}

impl HttpsClient for WindowsHttpsClient {
    fn get_bytes_bounded(&self, url: &str, max_bytes: u64) -> Result<Vec<u8>, UpdaterError> {
        let mut body = Vec::new();
        let _ = self.execute_get(url, max_bytes, |req, content_length, limit| {
            let cap_hint = content_length
                .unwrap_or(0)
                .min(limit)
                .min(STREAM_CHUNK_BYTES as u64) as usize;
            body.reserve(cap_hint);
            stream_body(req, content_length, limit, |chunk| {
                body.extend_from_slice(chunk);
                Ok(())
            })
        })?;
        Ok(body)
    }

    fn download_to_file_bounded(
        &self,
        url: &str,
        destination: &Path,
        max_bytes: u64,
    ) -> Result<u64, UpdaterError> {
        // Validate URL and destination path strictly BEFORE any OS network or file handle call.
        let _ = parse_https_parts(url)?;
        validate_destination_path(destination)?;

        self.execute_get(url, max_bytes, |req, content_length, limit| {
            let mut guard = PartialFileGuard::create_new(destination)?;
            let total = stream_body(req, content_length, limit, |chunk| guard.write_all(chunk))?;
            guard.commit()?;
            Ok(total)
        })
    }
}

/// Returns `(preferred_tls_mask, fallback_tls_mask)` restricting WinHTTP strictly to TLS 1.2+.
pub fn tls_protocol_flags() -> (u32, u32) {
    (
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
    )
}

/// Validates and parses an `https://` URL into host, port, and request path+query.
pub fn parse_https_parts(url: &str) -> Result<HttpsUrlParts, UpdaterError> {
    parse_https_url(url)
}

/// Returns `true` for standard HTTP redirect status codes handled by the updater.
pub fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Enforces `Content-Length <= max_bytes` before streaming begins.
pub fn validate_content_length(
    content_length: Option<u64>,
    max_bytes: u64,
) -> Result<(), UpdaterError> {
    if let Some(len) = content_length {
        if len > max_bytes {
            return Err(UpdaterError::download_too_large(max_bytes));
        }
    }
    Ok(())
}

/// Resolves an HTTP `Location` redirect target against `current_url` while blocking any
/// HTTPS->HTTP downgrade, unsafe scheme, userinfo, private/local IP, or malformed URL.
pub fn resolve_redirect_url(current_url: &str, location: &str) -> Result<String, UpdaterError> {
    let base = parse_https_parts(current_url).map_err(|_| UpdaterError::redirect_blocked())?;
    let trimmed = location.trim_matches(|c| c == ' ' || c == '\t');
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(UpdaterError::redirect_blocked());
    }

    let origin = if base.port == 443 {
        format!("https://{}", base.host)
    } else {
        format!("https://{}:{}", base.host, base.port)
    };

    let candidate = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        let first_delim = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
        if trimmed[..first_delim].contains(':') {
            // Explicit scheme: ONLY `https://` (case-insensitive) is permitted.
            if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
                format!("https://{}", &trimmed[8..])
            } else {
                return Err(UpdaterError::redirect_blocked());
            }
        } else if trimmed.starts_with('/') {
            format!("{origin}{trimmed}")
        } else if trimmed.starts_with('?') {
            let base_path = base
                .path_and_query
                .split_once('?')
                .map_or(base.path_and_query.as_str(), |(p, _)| p);
            format!("{origin}{base_path}{trimmed}")
        } else {
            let base_path = base
                .path_and_query
                .split_once('?')
                .map_or(base.path_and_query.as_str(), |(p, _)| p);
            let dir = match base_path.rfind('/') {
                Some(idx) => &base_path[..=idx],
                None => "/",
            };
            let (rel_path, query_suffix) = match trimmed.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (trimmed, None),
            };
            let rel_path = rel_path.split_once('#').map_or(rel_path, |(p, _)| p);
            let normalized = normalize_url_path(&format!("{dir}{rel_path}"));
            match query_suffix {
                Some(q) => format!("{origin}{normalized}?{q}"),
                None => format!("{origin}{normalized}"),
            }
        }
    };

    validate_https_url(&candidate).map_err(|_| UpdaterError::redirect_blocked())?;
    Ok(candidate)
}

fn normalize_url_path(raw: &str) -> String {
    let trailing_slash = raw.ends_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = stack.pop();
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        "/".to_owned()
    } else {
        let mut out = format!("/{}", stack.join("/"));
        if trailing_slash {
            out.push('/');
        }
        out
    }
}

/// Maps a Win32/WinHTTP error code into a safe localized [`UpdaterError`] without leaking
/// raw OS strings or secrets.
pub fn map_win32_error_code(code: u32) -> UpdaterError {
    match code {
        ERROR_WINHTTP_SECURE_CERT_CN_INVALID
        | ERROR_WINHTTP_SECURE_CERT_DATE_INVALID
        | ERROR_WINHTTP_SECURE_CERT_REVOKED
        | ERROR_WINHTTP_SECURE_CERT_REV_FAILED
        | ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE
        | ERROR_WINHTTP_SECURE_CHANNEL_ERROR
        | ERROR_WINHTTP_SECURE_FAILURE
        | ERROR_WINHTTP_SECURE_FAILURE_PROXY
        | ERROR_WINHTTP_SECURE_INVALID_CA
        | ERROR_WINHTTP_SECURE_INVALID_CERT => UpdaterError::tls_error(),
        _ => UpdaterError::network_error(),
    }
}

fn win32_code(err: &WinError) -> u32 {
    let raw = err.code().0 as u32;
    if raw & 0xffff_0000 == 0x8007_0000 {
        raw & 0xffff
    } else {
        raw
    }
}

fn map_win_error(err: WinError) -> UpdaterError {
    map_win32_error_code(win32_code(&err))
}

fn map_last_winhttp_error() -> UpdaterError {
    // SAFETY: called immediately after a failing WinHTTP call on the current thread.
    let code = unsafe { GetLastError() }.0;
    map_win32_error_code(code)
}

fn wide_str(s: &str) -> Result<Vec<u16>, UpdaterError> {
    if s.contains('\0') {
        return Err(UpdaterError::invalid_url());
    }
    let mut out: Vec<u16> = s.encode_utf16().collect();
    out.push(0);
    Ok(out)
}

fn query_status_code(req: &HInternet) -> Result<u16, UpdaterError> {
    let mut status: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    let mut index: u32 = 0;
    // SAFETY: `req` is a valid request handle after `WinHttpReceiveResponse`; `status` holds 4 bytes.
    unsafe {
        WinHttpQueryHeaders(
            req.as_raw(),
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut len,
            &mut index,
        )
    }
    .map_err(map_win_error)?;
    u16::try_from(status).map_err(|_| UpdaterError::network_error())
}

fn query_header_string(req: &HInternet, query_id: u32) -> Result<Option<String>, UpdaterError> {
    let mut byte_len: u32 = 0;
    let mut index: u32 = 0;
    // SAFETY: null buffer probes required byte length for `query_id`.
    let probe = unsafe {
        WinHttpQueryHeaders(
            req.as_raw(),
            query_id,
            PCWSTR::null(),
            None,
            &mut byte_len,
            &mut index,
        )
    };
    match probe {
        Ok(()) => return Ok(Some(String::new())),
        Err(err) => {
            let code = win32_code(&err);
            if code == ERROR_WINHTTP_HEADER_NOT_FOUND {
                return Ok(None);
            }
            if code != ERROR_INSUFFICIENT_BUFFER.0 {
                return Err(map_win32_error_code(code));
            }
        }
    }
    if byte_len == 0 || (byte_len as usize) > MAX_HEADER_BYTES {
        return Err(UpdaterError::network_error());
    }
    let u16_count = (byte_len as usize).div_ceil(2) + 1;
    let mut buf = vec![0u16; u16_count];
    let mut actual_bytes = (buf.len() * 2) as u32;
    let mut index: u32 = 0;
    // SAFETY: `buf` has byte capacity `actual_bytes`, valid writable memory for WinHTTP.
    unsafe {
        WinHttpQueryHeaders(
            req.as_raw(),
            query_id,
            PCWSTR::null(),
            Some(buf.as_mut_ptr().cast()),
            &mut actual_bytes,
            &mut index,
        )
    }
    .map_err(map_win_error)?;
    let used_u16 = (actual_bytes as usize / 2).min(buf.len());
    let trimmed = match buf[..used_u16].iter().position(|&c| c == 0) {
        Some(pos) => &buf[..pos],
        None => &buf[..used_u16],
    };
    let text = String::from_utf16(trimmed).map_err(|_| UpdaterError::network_error())?;
    Ok(Some(text))
}

fn query_content_length(req: &HInternet) -> Result<Option<u64>, UpdaterError> {
    let Some(raw) = query_header_string(req, WINHTTP_QUERY_CONTENT_LENGTH)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = trimmed
        .parse::<u64>()
        .map_err(|_| UpdaterError::network_error())?;
    Ok(Some(parsed))
}

fn stream_body<F>(
    req: &HInternet,
    expected_len: Option<u64>,
    max_bytes: u64,
    mut sink: F,
) -> Result<u64, UpdaterError>
where
    F: FnMut(&[u8]) -> Result<(), UpdaterError>,
{
    let mut total: u64 = 0;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let mut available: u32 = 0;
        // SAFETY: `req` is a valid response handle; `available` is writable stack memory.
        unsafe { WinHttpQueryDataAvailable(req.as_raw(), &mut available) }
            .map_err(map_win_error)?;
        if available == 0 {
            break;
        }
        let mut remaining = available;
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len()) as u32;
            let mut read_now: u32 = 0;
            // SAFETY: `buf` is writable for at least `to_read` bytes.
            unsafe {
                WinHttpReadData(
                    req.as_raw(),
                    buf.as_mut_ptr().cast(),
                    to_read,
                    &mut read_now,
                )
            }
            .map_err(map_win_error)?;
            if read_now == 0 {
                break;
            }
            total = total
                .checked_add(u64::from(read_now))
                .ok_or_else(|| UpdaterError::download_too_large(max_bytes))?;
            if total > max_bytes {
                return Err(UpdaterError::download_too_large(max_bytes));
            }
            sink(&buf[..read_now as usize])?;
            remaining = remaining.saturating_sub(read_now);
        }
    }
    if let Some(expected) = expected_len {
        if total != expected {
            return Err(UpdaterError::network_error());
        }
    }
    Ok(total)
}

fn validate_destination_path(destination: &Path) -> Result<(), UpdaterError> {
    if is_unsafe_external_path(destination) || !destination.is_absolute() {
        return Err(UpdaterError::io_error());
    }
    if destination
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(UpdaterError::io_error());
    }
    if destination.parent().is_none() {
        return Err(UpdaterError::io_error());
    }
    for ancestor in destination.ancestors().skip(1) {
        if ancestor.parent().is_none() {
            continue;
        }
        let meta = fs::symlink_metadata(ancestor).map_err(|_| UpdaterError::io_error())?;
        if !meta.is_dir()
            || meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_MASK) != 0
        {
            return Err(UpdaterError::io_error());
        }
    }
    Ok(())
}

/// Owns a newly created partial download file; drops the OS file handle BEFORE deleting the
/// partial file on any error or size overflow so Windows unlinks cleanly.
struct PartialFileGuard {
    path: PathBuf,
    file: Option<File>,
    committed: bool,
}

impl PartialFileGuard {
    fn create_new(path: &Path) -> Result<Self, UpdaterError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT_MASK)
            .open(path)
            .map_err(|_| UpdaterError::io_error())?;
        Ok(Self {
            path: path.to_path_buf(),
            file: Some(file),
            committed: false,
        })
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), UpdaterError> {
        let file = self.file.as_mut().ok_or_else(UpdaterError::io_error)?;
        file.write_all(bytes).map_err(|_| UpdaterError::io_error())
    }

    fn commit(&mut self) -> Result<(), UpdaterError> {
        let file = self.file.take().ok_or_else(UpdaterError::io_error)?;
        file.sync_all().map_err(|_| UpdaterError::io_error())?;
        drop(file);
        self.committed = true;
        Ok(())
    }
}

impl Drop for PartialFileGuard {
    fn drop(&mut self) {
        // Close file handle before removing partial output on Windows.
        let _ = self.file.take();
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct HInternet(*mut c_void);

impl HInternet {
    fn new(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn as_raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for HInternet {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null handle uniquely owned by this guard.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
