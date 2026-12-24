//! Secret-reference management (zero plaintext getters) and manual HTTPS + Ed25519 signed updater
//! Tauri commands. Strictly user-triggered: ZERO startup or background network calls.

use crate::paths::{DataPaths, Mode};
use hajimi_core::{
    updater::{
        self, decode_public_key_b64, lock_and_verify_staged_installer_file, parse_sha256_hex,
        UpdateCheckResult, UpdateMode, VerifiedInstaller, VerifiedUpdateManifest,
        DEFAULT_RELEASE_PUBLIC_KEY_B64, DEFAULT_UPDATE_MANIFEST_URL,
    },
    validate_network_host, validate_secret_ref, LocalizedMessage, UploadProtocol, Zeroizing,
};
use hajimi_platform::{
    network_actions, platform_error_to_localized, windows::WindowsPlatform,
    windows_http::WindowsHttpsClient, SecretStore,
};
use serde::Serialize;
use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tauri::State;

const CREDENTIAL_APP_NAME: &str = "HAJIMI-Drop";
const UPDATES_STAGING_DIR: &str = "updates";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StagedInstallerSummary {
    pub version: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdaterInfo {
    pub current_version: String,
    pub mode: UpdateMode,
    pub manifest_url: String,
    pub staged_installer: Option<StagedInstallerSummary>,
}

#[derive(Default)]
struct UpdaterStateInner {
    verified_manifest: Option<VerifiedUpdateManifest>,
    staged_installer: Option<VerifiedInstaller>,
}

/// Host-owned record of the most recently verified update manifest and staged installer during
/// this session. `download_verified_installer` ONLY downloads from a host-cached
/// [`VerifiedUpdateManifest`] sealed by `check_for_updates`, and `launch_verified_installer` ONLY
/// executes a host-verified path after re-verifying its on-disk SHA-256 digest.
#[derive(Default)]
pub struct UpdaterState(Mutex<UpdaterStateInner>);

impl UpdaterState {
    fn summary(&self) -> Option<StagedInstallerSummary> {
        let guard = self.0.lock().ok()?;
        guard
            .staged_installer
            .as_ref()
            .map(|v| StagedInstallerSummary {
                version: v.version.clone(),
                sha256: v.sha256.clone(),
                size_bytes: v.size_bytes,
            })
    }

    fn record_check_result(&self, result: &UpdateCheckResult) -> Result<(), LocalizedMessage> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| LocalizedMessage::new("updater.io_error"))?;
        if result.update_available {
            if let Some(verified) = result.verified.clone() {
                let expected_sha = parse_sha256_hex(&verified.manifest().installer_sha256).ok();
                let staged_matches = guard.staged_installer.as_ref().is_some_and(|staged| {
                    staged.version == verified.manifest().version
                        && expected_sha.is_some()
                        && parse_sha256_hex(&staged.sha256).ok() == expected_sha
                });
                if !staged_matches {
                    guard.staged_installer = None;
                }
                guard.verified_manifest = Some(verified);
                return Ok(());
            }
        }
        guard.verified_manifest = None;
        guard.staged_installer = None;
        Ok(())
    }

    fn verified_manifest(&self) -> Result<VerifiedUpdateManifest, LocalizedMessage> {
        let guard = self
            .0
            .lock()
            .map_err(|_| LocalizedMessage::new("updater.io_error"))?;
        let Some(cached) = guard.verified_manifest.as_ref() else {
            return Err(LocalizedMessage::new("updater.signature_invalid"));
        };
        Ok(cached.clone())
    }

    fn set_staged(&self, verified: VerifiedInstaller) -> Result<(), LocalizedMessage> {
        let mut guard = self
            .0
            .lock()
            .map_err(|_| LocalizedMessage::new("updater.io_error"))?;
        // A newer check can finish while the download is off the UI thread.
        if !guard.verified_manifest.as_ref().is_some_and(|cached| {
            let manifest = cached.manifest();
            manifest.version == verified.version
                && manifest
                    .installer_sha256
                    .eq_ignore_ascii_case(&verified.sha256)
        }) {
            return Err(LocalizedMessage::new("updater.signature_invalid"));
        }
        guard.staged_installer = Some(verified);
        Ok(())
    }

    fn take_matching(&self, expected_sha256: &str) -> Result<VerifiedInstaller, LocalizedMessage> {
        let expected_bytes = parse_sha256_hex(expected_sha256).map_err(|e| e.message)?;
        let mut guard = self
            .0
            .lock()
            .map_err(|_| LocalizedMessage::new("updater.io_error"))?;
        let Some(staged) = guard.staged_installer.as_ref() else {
            return Err(LocalizedMessage::new("updater.no_staged_installer"));
        };
        let staged_bytes = parse_sha256_hex(&staged.sha256).map_err(|e| e.message)?;
        if staged_bytes != expected_bytes {
            return Err(LocalizedMessage::new("updater.checksum_mismatch"));
        }
        guard
            .staged_installer
            .take()
            .ok_or_else(|| LocalizedMessage::new("updater.no_staged_installer"))
    }
}

pub(crate) fn update_mode_for(mode: &Mode) -> UpdateMode {
    match mode {
        Mode::Portable => UpdateMode::Portable,
        Mode::Installed => UpdateMode::Installed,
    }
}

fn staging_dir_for(paths: &DataPaths) -> PathBuf {
    paths.root.join(UPDATES_STAGING_DIR)
}

fn build_updater_info(mode: &Mode, state: &UpdaterState) -> UpdaterInfo {
    UpdaterInfo {
        current_version: env!("CARGO_PKG_VERSION").to_owned(),
        mode: update_mode_for(mode),
        manifest_url: DEFAULT_UPDATE_MANIFEST_URL.to_owned(),
        staged_installer: state.summary(),
    }
}

fn current_secret_store() -> Result<WindowsPlatform, LocalizedMessage> {
    let exe = env::current_exe().map_err(|_| LocalizedMessage::new("crypto.store_unavailable"))?;
    WindowsPlatform::new(CREDENTIAL_APP_NAME, &exe, &[]).map_err(platform_error_to_localized)
}

pub(crate) fn has_secret_ref_with(
    store: &dyn SecretStore,
    secret_ref: &str,
) -> Result<bool, LocalizedMessage> {
    validate_secret_ref(secret_ref).map_err(|e| e.message)?;
    let fetched = store
        .get_secret(secret_ref)
        .map_err(platform_error_to_localized)?;
    // Scrub any fetched credential bytes immediately without exposing them.
    let present = fetched.map(Zeroizing::new).is_some();
    Ok(present)
}

/// Win32 `CredWriteW` 凭据载荷上限（`CRED_MAX_CREDENTIAL_BLOB_SIZE` = 2560 字节）。
pub(crate) const MAX_WINDOWS_CREDENTIAL_BLOB_BYTES: usize = 2560;

pub(crate) fn set_secret_ref_with(
    store: &mut dyn SecretStore,
    secret_ref: &str,
    secret_bytes: &Zeroizing<Vec<u8>>,
) -> Result<(), LocalizedMessage> {
    validate_secret_ref(secret_ref).map_err(|e| e.message)?;
    if secret_bytes.is_empty() {
        return Err(LocalizedMessage::new("crypto.empty_passphrase"));
    }
    // 修改点(S6-04): 校验凭据体积不超过 Win32 Credential Manager 2560 字节上限，优先提示使用 Ed25519 私钥
    if secret_bytes.len() > MAX_WINDOWS_CREDENTIAL_BLOB_BYTES {
        let mut msg = LocalizedMessage::new("crypto.secret_too_large");
        msg.params.insert(
            "max_bytes".into(),
            serde_json::json!(MAX_WINDOWS_CREDENTIAL_BLOB_BYTES),
        );
        return Err(msg);
    }
    store
        .set_secret(secret_ref, secret_bytes)
        .map_err(platform_error_to_localized)
}

pub(crate) fn delete_secret_ref_with(
    store: &mut dyn SecretStore,
    secret_ref: &str,
) -> Result<(), LocalizedMessage> {
    validate_secret_ref(secret_ref).map_err(|e| e.message)?;
    store
        .delete_secret(secret_ref)
        .map_err(platform_error_to_localized)
}

/// Checks whether a secret reference currently has a stored credential in Windows Credential Manager.
/// Never returns plaintext credential material.
#[tauri::command]
pub async fn has_secret_ref(secret_ref: String) -> Result<bool, LocalizedMessage> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = current_secret_store()?;
        has_secret_ref_with(&store, &secret_ref)
    })
    .await
    .map_err(|_| LocalizedMessage::new("crypto.store_unavailable"))?
}

/// Stores or replaces a non-empty passphrase for `secret_ref` in Windows Credential Manager.
/// Zeroizes the in-memory secret buffer on drop and never echoes `secret_ref` or secret contents.
#[tauri::command]
pub async fn set_secret_ref(secret_ref: String, secret: String) -> Result<(), LocalizedMessage> {
    let secret_bytes = Zeroizing::new(secret.into_bytes());
    tauri::async_runtime::spawn_blocking(move || {
        let mut store = current_secret_store()?;
        set_secret_ref_with(&mut store, &secret_ref, &secret_bytes)
    })
    .await
    .map_err(|_| LocalizedMessage::new("crypto.store_unavailable"))?
}

/// Deletes any stored credential for `secret_ref` from Windows Credential Manager (idempotent).
#[tauri::command]
pub async fn delete_secret_ref(secret_ref: String) -> Result<(), LocalizedMessage> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut store = current_secret_store()?;
        delete_secret_ref_with(&mut store, &secret_ref)
    })
    .await
    .map_err(|_| LocalizedMessage::new("crypto.store_unavailable"))?
}

// 修改点(Phase B1): 手动探测 SFTP/FTPS 端点指纹返回体（供前端一键填入主机公钥或自签证书指纹）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadProbeResponse {
    pub fingerprint_sha256: String,
    pub system_ca_trusted: Option<bool>,
}

pub(crate) fn probe_upload_fingerprint_sync(
    protocol: UploadProtocol,
    host: &str,
    port: u16,
) -> Result<UploadProbeResponse, LocalizedMessage> {
    let trimmed = host.trim();
    if port == 0 {
        return Err(LocalizedMessage::new("network.host_invalid"));
    }
    validate_network_host(trimmed).map_err(|e| e.message)?;
    let res = network_actions::probe_upload_fingerprint(protocol, trimmed, port)?;
    Ok(UploadProbeResponse {
        fingerprint_sha256: res.fingerprint_sha256,
        system_ca_trusted: res.system_ca_trusted,
    })
}

/// Strictly user-triggered probe of an encrypted SFTP/FTPS target fingerprint.
/// Sends ZERO credentials, enforces SSRF host blocking, and runs off the UI thread.
#[tauri::command]
pub async fn probe_upload_fingerprint(
    protocol: UploadProtocol,
    host: String,
    port: u16,
) -> Result<UploadProbeResponse, LocalizedMessage> {
    tauri::async_runtime::spawn_blocking(move || {
        probe_upload_fingerprint_sync(protocol, &host, port)
    })
    .await
    .map_err(|_| LocalizedMessage::new("network.connect_failed"))?
}

/// Returns local updater metadata (current version, mode, default URL, and staged summary).
/// Strictly offline — performs zero network requests.
#[tauri::command]
pub fn get_updater_info(
    paths: State<'_, DataPaths>,
    state: State<'_, UpdaterState>,
) -> UpdaterInfo {
    build_updater_info(&paths.mode, &state)
}

/// Explicitly checks for a signed update manifest over HTTPS with strict Ed25519 verification.
/// Invoked ONLY when the user manually clicks "Check for Updates".
#[tauri::command]
pub async fn check_for_updates(
    paths: State<'_, DataPaths>,
    state: State<'_, UpdaterState>,
) -> Result<UpdateCheckResult, LocalizedMessage> {
    let mode = update_mode_for(&paths.mode);
    let url = DEFAULT_UPDATE_MANIFEST_URL.to_owned();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let key = decode_public_key_b64(DEFAULT_RELEASE_PUBLIC_KEY_B64).map_err(|e| e.message)?;
        let client = WindowsHttpsClient::new();
        updater::check_for_updates(&client, &url, env!("CARGO_PKG_VERSION"), mode, &key)
            .map_err(|e| e.message)
    })
    .await
    .map_err(|_| LocalizedMessage::new("updater.network_error"))??;
    state.record_check_result(&result)?;
    Ok(result)
}

/// Downloads and SHA-256 verifies the installer into the isolated `updates` staging directory
/// solely from the host-cached [`VerifiedUpdateManifest`] sealed by `check_for_updates`.
/// Refuses immediately in Portable mode or if no matching verified manifest is cached.
#[tauri::command]
pub async fn download_verified_installer(
    paths: State<'_, DataPaths>,
    state: State<'_, UpdaterState>,
) -> Result<VerifiedInstaller, LocalizedMessage> {
    download_cached(&paths, &state).await
}

async fn download_cached(
    paths: &DataPaths,
    state: &UpdaterState,
) -> Result<VerifiedInstaller, LocalizedMessage> {
    let mode = update_mode_for(&paths.mode);
    if mode == UpdateMode::Portable {
        return Err(LocalizedMessage::new("updater.portable_download_forbidden"));
    }
    let verified_manifest = state.verified_manifest()?;
    let staging = staging_dir_for(paths);
    let verified = tauri::async_runtime::spawn_blocking(move || {
        let client = WindowsHttpsClient::new();
        updater::download_verified_installer(&client, &verified_manifest, mode, &staging)
            .map_err(|e| e.message)
    })
    .await
    .map_err(|_| LocalizedMessage::new("updater.network_error"))??;
    state.set_staged(verified.clone())?;
    Ok(verified)
}

fn take_for_launch(
    mode: &Mode,
    state: &UpdaterState,
    expected_sha256: &str,
) -> Result<VerifiedInstaller, LocalizedMessage> {
    if update_mode_for(mode) == UpdateMode::Portable {
        return Err(LocalizedMessage::new("updater.portable_download_forbidden"));
    }
    state.take_matching(expected_sha256)
}

fn launch_locked(
    staging_dir: &Path,
    staged: VerifiedInstaller,
    launcher: impl FnOnce(&Path) -> Result<(), LocalizedMessage>,
) -> Result<(), LocalizedMessage> {
    let _lock = lock_and_verify_staged_installer_file(staging_dir, &staged.path, &staged.sha256)
        .map_err(|e| e.message)?;
    launcher(&staged.path)
}

fn spawn_verified_installer_direct(path: &Path) -> Result<(), LocalizedMessage> {
    // Launch the verified installer .exe directly without cmd.exe / shell and with zero untrusted args.
    let ext_is_exe = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    if !ext_is_exe {
        return Err(LocalizedMessage::new("updater.launch_failed"));
    }
    Command::new(path)
        .spawn()
        .map(|_| ())
        .map_err(|_| LocalizedMessage::new("updater.launch_failed"))
}

/// Re-verifies the host-staged installer on disk (non-reparse path inside `updates` + SHA-256)
/// and launches it directly without invoking any shell. Consumes the staged record on launch.
#[tauri::command]
pub async fn launch_verified_installer(
    paths: State<'_, DataPaths>,
    state: State<'_, UpdaterState>,
    expected_sha256: String,
) -> Result<(), LocalizedMessage> {
    // Once consumed, even a failed launch requires a fresh download. Never restore a
    // tampered file or overwrite the result of a concurrent manifest check.
    let staged = take_for_launch(&paths.mode, &state, &expected_sha256)?;
    let staging = staging_dir_for(&paths);
    tauri::async_runtime::spawn_blocking(move || {
        launch_locked(&staging, staged, spawn_verified_installer_direct)
    })
    .await
    .map_err(|_| LocalizedMessage::new("updater.launch_failed"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use hajimi_core::updater::UpdateManifest;
    use hajimi_core::updater::{HttpsClient, UpdaterError};
    use hajimi_platform::mock::MockPlatform;
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn verify_and_launch_staged_with(
        mode: &Mode,
        staging: &Path,
        state: &UpdaterState,
        digest: &str,
        launcher: impl FnOnce(&Path) -> Result<(), LocalizedMessage>,
    ) -> Result<(), LocalizedMessage> {
        launch_locked(staging, take_for_launch(mode, state, digest)?, launcher)
    }

    #[test]
    fn s5_r4_ipc_only_accepts_host_state_and_requires_signed_check() -> std::io::Result<()> {
        let _: fn(State<'static, DataPaths>, State<'static, UpdaterState>) -> _ = check_for_updates;
        let _: fn(State<'static, DataPaths>, State<'static, UpdaterState>) -> _ =
            download_verified_installer;
        let dir = TempDir::new("no-check")?;
        let paths = DataPaths::new(Mode::Installed, dir.0.clone())?;
        let state = UpdaterState::default();
        let result = tauri::async_runtime::block_on(download_cached(&paths, &state));
        assert_eq!(
            result.err().map(|e| e.key),
            Some("updater.signature_invalid".into())
        );
        assert!(!staging_dir_for(&paths).exists());
        Ok(())
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> std::io::Result<Self> {
            let root = std::env::current_exe()?.with_file_name(format!(
                "s507-updater-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir_all(&root)?;
            Ok(Self(root))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct StubHttps {
        envelope: Vec<u8>,
        payload: Vec<u8>,
    }

    impl HttpsClient for StubHttps {
        fn get_bytes_bounded(&self, _url: &str, _max_bytes: u64) -> Result<Vec<u8>, UpdaterError> {
            Ok(self.envelope.clone())
        }

        fn download_to_file_bounded(
            &self,
            _url: &str,
            destination: &Path,
            _max_bytes: u64,
        ) -> Result<u64, UpdaterError> {
            fs::write(destination, &self.payload).map_err(|_| UpdaterError::io_error())?;
            Ok(self.payload.len() as u64)
        }
    }

    fn verify_sample_manifest(
        manifest: &UpdateManifest,
        payload: &[u8],
        mode: UpdateMode,
    ) -> Result<(StubHttps, UpdateCheckResult, VerifiedUpdateManifest), Box<dyn std::error::Error>>
    {
        let (envelope, verifying_key) = updater::sign_manifest_envelope(manifest, &[0x5Au8; 32])?;
        let client = StubHttps {
            envelope,
            payload: payload.to_vec(),
        };
        let check = updater::check_for_updates(
            &client,
            DEFAULT_UPDATE_MANIFEST_URL,
            "0.1.0",
            mode,
            &verifying_key,
        )?;
        let verified = check
            .verified
            .clone()
            .ok_or("expected sealed VerifiedUpdateManifest")?;
        Ok((client, check, verified))
    }

    fn sha256_of_hello_installer() -> (&'static [u8], &'static str) {
        // SHA-256("MZ-hajimi-test-installer")
        // Precomputed via core's own verification path inside tests or verified digest below.
        // Using exact SHA-256("hello") = 2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
        (
            b"hello",
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        )
    }

    fn sample_manifest(sha256: &str) -> UpdateManifest {
        UpdateManifest {
            schema_version: 1,
            version: "0.2.0".to_owned(),
            published_at: "2026-12-18T00:00:00Z".to_owned(),
            installer_url: "https://updates.hajimi-drop.example/v0.2.0/setup.exe".to_owned(),
            installer_sha256: sha256.to_owned(),
            portable_url: "https://updates.hajimi-drop.example/v0.2.0/portable.zip".to_owned(),
            portable_sha256: sha256.to_owned(),
            notes_url: "https://updates.hajimi-drop.example/v0.2.0/notes".to_owned(),
        }
    }

    #[test]
    fn updater_info_maps_portable_and_installed_modes_without_networking() {
        let state = UpdaterState::default();
        let portable = build_updater_info(&Mode::Portable, &state);
        assert_eq!(portable.mode, UpdateMode::Portable);
        assert_eq!(portable.current_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(portable.manifest_url, DEFAULT_UPDATE_MANIFEST_URL);
        assert!(portable.staged_installer.is_none());

        let installed = build_updater_info(&Mode::Installed, &state);
        assert_eq!(installed.mode, UpdateMode::Installed);
    }

    #[test]
    fn portable_mode_refuses_download_and_launch() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("portable")?;
        let (payload, digest) = sha256_of_hello_installer();
        let manifest = sample_manifest(digest);
        let (client, _check, verified_manifest) =
            verify_sample_manifest(&manifest, payload, UpdateMode::Portable)?;
        let Err(err) = updater::download_verified_installer(
            &client,
            &verified_manifest,
            UpdateMode::Portable,
            &dir.0,
        ) else {
            return Err("portable download must fail closed".into());
        };
        assert_eq!(err.message.key, "updater.portable_download_forbidden");

        let state = UpdaterState::default();
        let Err(launch_err) =
            verify_and_launch_staged_with(&Mode::Portable, &dir.0, &state, digest, |_| Ok(()))
        else {
            return Err("portable launch must fail closed".into());
        };
        assert_eq!(launch_err.key, "updater.portable_download_forbidden");
        Ok(())
    }

    #[test]
    fn installed_staged_installer_verifies_sha256_before_launch_and_blocks_tampering(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("installed")?;
        let staging = dir.0.join(UPDATES_STAGING_DIR);
        let (payload, digest) = sha256_of_hello_installer();
        let manifest = sample_manifest(digest);
        let (client, check, verified_manifest) =
            verify_sample_manifest(&manifest, payload, UpdateMode::Installed)?;

        // UpdaterState refuses download requests when no verified manifest is cached or mismatched.
        let state = UpdaterState::default();
        assert_eq!(
            state.verified_manifest().err().map(|e| e.key),
            Some("updater.signature_invalid".to_owned())
        );
        state
            .record_check_result(&check)
            .map_err(|e| std::io::Error::other(e.key))?;
        let cached = state
            .verified_manifest()
            .map_err(|e| std::io::Error::other(e.key))?;
        assert_eq!(cached, verified_manifest);

        let verified = updater::download_verified_installer(
            &client,
            &cached,
            UpdateMode::Installed,
            &staging,
        )?;
        state
            .set_staged(verified.clone())
            .map_err(|e| std::io::Error::other(e.key))?;

        // Info exposes only version/sha256/size — never arbitrary path injection.
        let info = build_updater_info(&Mode::Installed, &state);
        assert_eq!(
            info.staged_installer,
            Some(StagedInstallerSummary {
                version: "0.2.0".to_owned(),
                sha256: digest.to_owned(),
                size_bytes: 5,
            })
        );

        // Wrong expected SHA-256 fails without launching or consuming valid state.
        let wrong_digest = "0000000000000000000000000000000000000000000000000000000000000000";
        let Err(mismatch) =
            verify_and_launch_staged_with(&Mode::Installed, &staging, &state, wrong_digest, |_| {
                Ok(())
            })
        else {
            return Err("mismatched sha256 must fail".into());
        };
        assert_eq!(mismatch.key, "updater.checksum_mismatch");

        // Tampering with staged file on disk before launch MUST fail closed.
        fs::write(&verified.path, b"tampered-binary")?;
        let launched = AtomicBool::new(false);
        let Err(tamper_err) = verify_and_launch_staged_with(
            &Mode::Installed,
            &staging,
            &state,
            &digest.to_ascii_uppercase(),
            |_| {
                launched.store(true, Ordering::SeqCst);
                Ok(())
            },
        ) else {
            return Err("tampered staged installer must fail SHA-256 recheck".into());
        };
        assert_eq!(tamper_err.key, "updater.checksum_mismatch");
        assert!(!launched.load(Ordering::SeqCst));
        assert!(state.summary().is_none());

        // Re-stage authentic payload and verify clean launch + single-use consumption.
        fs::write(&verified.path, payload)?;
        state
            .set_staged(verified.clone())
            .map_err(|e| std::io::Error::other(e.key))?;
        let failed =
            verify_and_launch_staged_with(&Mode::Installed, &staging, &state, digest, |_| {
                Err(LocalizedMessage::new("updater.launch_failed"))
            });
        assert_eq!(
            failed.err().map(|e| e.key),
            Some("updater.launch_failed".to_owned())
        );
        assert!(state.summary().is_none());
        let cached = state
            .verified_manifest()
            .map_err(|e| std::io::Error::other(e.key))?;
        let verified = updater::download_verified_installer(
            &client,
            &cached,
            UpdateMode::Installed,
            &staging,
        )?;
        state
            .set_staged(verified.clone())
            .map_err(|e| std::io::Error::other(e.key))?;
        let mut launched_path = None;
        verify_and_launch_staged_with(&Mode::Installed, &staging, &state, digest, |p| {
            launched_path = Some(p.to_path_buf());
            let concurrent_write = fs::OpenOptions::new().write(true).open(p);
            assert!(
                concurrent_write.is_err(),
                "verified read lock must block writes throughout launcher callback"
            );
            Ok(())
        })
        .map_err(|e| std::io::Error::other(e.key))?;
        assert_eq!(launched_path.as_deref(), Some(verified.path.as_path()));

        // Consumed after launch — second call fails with no_staged_installer.
        let Err(replay) =
            verify_and_launch_staged_with(&Mode::Installed, &staging, &state, digest, |_| Ok(()))
        else {
            return Err("second launch without restaging must fail".into());
        };
        assert_eq!(replay.key, "updater.no_staged_installer");
        state
            .set_staged(verified.clone())
            .map_err(|e| std::io::Error::other(e.key))?;
        let (_, newer, _) = verify_sample_manifest(
            &sample_manifest(wrong_digest),
            payload,
            UpdateMode::Installed,
        )?;
        assert_eq!(state.record_check_result(&newer), Ok(()));
        assert!(state.summary().is_none());
        assert!(state.set_staged(verified).is_err());
        let mut unavailable = newer;
        unavailable.update_available = false;
        assert_eq!(state.record_check_result(&unavailable), Ok(()));
        assert!(state.verified_manifest().is_err());
        Ok(())
    }

    #[test]
    fn secret_ref_crud_validates_rejects_empty_and_never_echoes_secret_or_ref() {
        let mut store = MockPlatform::default();

        // Invalid refs fail with action.secret_ref_invalid and never echo the ref.
        let bad_ref = "bad ref/secret";
        let err = match has_secret_ref_with(&store, bad_ref) {
            Err(err) => err,
            Ok(_) => panic!("invalid ref must fail"),
        };
        assert_eq!(err.key, "action.secret_ref_invalid");
        assert!(!format!("{err:?}").contains(bad_ref));

        // Empty passphrase is rejected cleanly without writing to store.
        let empty_secret = Zeroizing::new(Vec::new());
        // 修改点(S6-04): 超出 Win32 CredWriteW 2560 字节上限时必须在落盘前返回 crypto.secret_too_large
        let oversized = Zeroizing::new(vec![b'x'; MAX_WINDOWS_CREDENTIAL_BLOB_BYTES + 1]);
        let too_large_err = match set_secret_ref_with(&mut store, "vault.big", &oversized) {
            Err(err) => err,
            Ok(()) => panic!("oversized secret must fail"),
        };
        assert_eq!(too_large_err.key, "crypto.secret_too_large");
        assert_eq!(
            too_large_err
                .params
                .get("max_bytes")
                .and_then(|v| v.as_u64()),
            Some(MAX_WINDOWS_CREDENTIAL_BLOB_BYTES as u64)
        );
        assert_eq!(has_secret_ref_with(&store, "vault.big"), Ok(false));
        let empty_err = match set_secret_ref_with(&mut store, "vault-key-1", &empty_secret) {
            Err(err) => err,
            Ok(_) => panic!("empty secret must fail"),
        };
        assert_eq!(empty_err.key, "crypto.empty_passphrase");
        assert_eq!(has_secret_ref_with(&store, "vault-key-1"), Ok(false));

        // Valid set -> has == true -> delete -> has == false.
        let secret = Zeroizing::new(b"TopSecret-Passphrase-987!".to_vec());
        assert_eq!(
            set_secret_ref_with(&mut store, "vault-key-1", &secret),
            Ok(())
        );
        assert_eq!(has_secret_ref_with(&store, "vault-key-1"), Ok(true));
        assert_eq!(delete_secret_ref_with(&mut store, "vault-key-1"), Ok(()));
        assert_eq!(has_secret_ref_with(&store, "vault-key-1"), Ok(false));
        // Idempotent delete.
        assert_eq!(delete_secret_ref_with(&mut store, "vault-key-1"), Ok(()));
    }

    // 修改点(Phase B1 离线单测): 验证 probe_upload_fingerprint_sync 的 SSRF/端口前置拦截与响应 DTO 序列化
    #[test]
    fn probe_upload_fingerprint_rejects_ssrf_and_invalid_inputs_offline() {
        assert_eq!(
            probe_upload_fingerprint_sync(UploadProtocol::Sftp, "127.0.0.1", 22)
                .err()
                .map(|e| e.key),
            Some("network.host_blocked".to_owned())
        );
        assert_eq!(
            probe_upload_fingerprint_sync(UploadProtocol::FtpsExplicit, "  ", 21)
                .err()
                .map(|e| e.key),
            Some("network.host_invalid".to_owned())
        );
        assert_eq!(
            probe_upload_fingerprint_sync(UploadProtocol::FtpsImplicit, "nas.example.com", 0)
                .err()
                .map(|e| e.key),
            Some("network.host_invalid".to_owned())
        );
        let serialized = serde_json::to_value(UploadProbeResponse {
            fingerprint_sha256: "SHA256:abc".to_owned(),
            system_ca_trusted: Some(false),
        })
        .ok();
        assert_eq!(
            serialized,
            Some(serde_json::json!({
                "fingerprint_sha256": "SHA256:abc",
                "system_ca_trusted": false
            }))
        );
    }
}
