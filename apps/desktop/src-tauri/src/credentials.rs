//! One serialized credential route for IPC, rules, watches and the pipe.
//! The enable marker is durable intent, not a hint to try a different store.
use crate::{
    atomic_io::write_atomic_create_new,
    paths::{DataPaths, Mode},
    portable_vault::{PortableVault, VaultError, VaultState, MAX_PASSWORD_BYTES},
};
use hajimi_core::{
    fs_ops::{BoundFile, FsPlatform, NodeKind},
    LocalizedMessage, Zeroizing,
};
use hajimi_platform::{
    platform_error_to_localized,
    vault_paths::{has_evidence, VAULT_MARKER},
    windows_fs::WindowsFs,
    SecretStore,
};
use serde::Serialize;
use std::{
    io::{self, Read},
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::State;

#[cfg(test)]
mod tests;

const MARKER: &[u8] = b"HAJIMI-Drop portable vault v1\n";
type Result<T> = std::result::Result<T, LocalizedMessage>;

#[derive(Clone)]
pub(crate) struct Credentials(Arc<Mutex<Option<Router>>>);

struct Router {
    system: Box<dyn SecretStore>,
    portable: Option<Portable>,
}

struct Portable {
    root: PathBuf,
    vault: PortableVault,
    // Once observed, removing BOTH files cannot switch this process back.
    required: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Route {
    System,
    Locked,
    Unlocked,
    Error,
}

#[derive(Debug, Serialize)]
pub(crate) struct VaultStatus {
    portable_mode: bool,
    state: Route,
    error_key: Option<&'static str>,
}

fn vault_key(error: VaultError) -> &'static str {
    match error {
        VaultError::InvalidPassword => "vault.password_length",
        VaultError::Locked => "vault.locked",
        VaultError::AlreadyUnlocked => "vault.already_unlocked",
        VaultError::AlreadyExists => "vault.already_enabled",
        VaultError::Missing => "vault.missing",
        VaultError::Changed => "vault.changed",
        VaultError::Authentication => "vault.authentication",
        VaultError::InvalidFormat | VaultError::UnsupportedVersion | VaultError::TooLarge => {
            "vault.format"
        }
        VaultError::InvalidReference => "action.secret_ref_invalid",
        VaultError::UnsafePath | VaultError::Crypto | VaultError::Io => "vault.unavailable",
    }
}

impl Portable {
    fn open_marker(&self) -> std::result::Result<BoundFile, &'static str> {
        let path = self.root.join(VAULT_MARKER);
        let fs = WindowsFs::new();
        let invalid = |_| "vault.marker_invalid";
        let meta = fs.inspect(&path).map_err(invalid)?;
        if meta.kind != NodeKind::File || meta.size != MARKER.len() as u64 {
            return Err("vault.marker_invalid");
        }
        let mut file = fs.open_read(&path, &meta).map_err(invalid)?;
        let mut bytes = [0; MARKER.len()];
        file.read_exact(&mut bytes).map_err(invalid)?;
        if bytes != MARKER {
            return Err("vault.marker_invalid");
        }
        Ok(file)
    }

    // Keep the no-follow read handle (and bound ancestors) until the
    // caller has finished reading/writing or unlocking the vault.
    fn inspect(&mut self) -> std::result::Result<(Route, Option<BoundFile>), &'static str> {
        if !self.required {
            let unavailable = |_| "vault.unavailable";
            if WindowsFs::new()
                .inspect(&self.root)
                .map_err(unavailable)?
                .kind
                != NodeKind::Directory
            {
                return Err("vault.unavailable");
            }
            if !has_evidence(&self.root).map_err(unavailable)? {
                return Ok((Route::System, None));
            }
            self.required = true;
        }
        let marker = self.open_marker()?;
        let route = match self.vault.state().map_err(vault_key)? {
            VaultState::Missing => return Err("vault.missing"),
            VaultState::Locked => Route::Locked,
            VaultState::Unlocked => Route::Unlocked,
        };
        Ok((route, Some(marker)))
    }

    fn route(&mut self) -> std::result::Result<(Route, Option<BoundFile>), &'static str> {
        self.inspect().inspect_err(|_| {
            self.required = true;
            self.vault.lock();
        })
    }

    fn activate(&mut self, password: &[u8], create: bool) -> Result<()> {
        let (route, _marker) = self.route().map_err(LocalizedMessage::new)?;
        if password.is_empty() || password.len() > MAX_PASSWORD_BYTES {
            return Err(LocalizedMessage::new("vault.password_length"));
        }
        if create {
            if route != Route::System {
                return Err(LocalizedMessage::new("vault.already_enabled"));
            }
            // Commit intent FIRST, exclusively. If KDF or vault publication
            // fails, the surviving marker still forbids Windows on restart.
            self.required = true;
            let fs = WindowsFs::new();
            let marker_error = |_: io::Error| LocalizedMessage::new("vault.marker_failed");
            let dir = fs.inspect(&self.root).map_err(marker_error)?;
            let _held = fs
                .bind_ancestors(&[(self.root.clone(), dir.identity)])
                .map_err(marker_error)?;
            write_atomic_create_new(&self.root.join(VAULT_MARKER), MARKER).map_err(marker_error)?;
            let _created = self.open_marker().map_err(LocalizedMessage::new)?;
            self.vault.create(password)
        } else {
            if route == Route::System {
                return Err(LocalizedMessage::new("vault.not_enabled"));
            }
            self.vault.unlock(password)
        }
        .map_err(|e| LocalizedMessage::new(vault_key(e)))
    }
}

impl Router {
    fn status(&mut self) -> VaultStatus {
        let route = self
            .portable
            .as_mut()
            .map_or(Ok(Route::System), |p| p.route().map(|(r, _)| r));
        VaultStatus {
            portable_mode: self.portable.is_some(),
            state: route.unwrap_or(Route::Error),
            error_key: route.err(),
        }
    }

    fn portable(&mut self) -> Result<&mut Portable> {
        self.portable
            .as_mut()
            .ok_or_else(|| LocalizedMessage::new("vault.portable_only"))
    }
}

impl Credentials {
    pub(crate) fn new(paths: &DataPaths, system: impl SecretStore + 'static) -> Self {
        let portable = (paths.mode == Mode::Portable).then(|| Portable {
            root: paths.root.clone(),
            required: has_evidence(&paths.root).unwrap_or(true),
            vault: PortableVault::new(&paths.root),
        });
        Self(Arc::new(Mutex::new(Some(Router {
            system: Box::new(system),
            portable,
        }))))
    }

    fn access<T>(&self, op: impl FnOnce(&mut Router) -> Result<T>) -> Result<T> {
        let unavailable = || LocalizedMessage::new("crypto.store_unavailable");
        let mut guard = self.0.lock().map_err(|_| unavailable())?;
        op(guard.as_mut().ok_or_else(unavailable)?)
    }

    pub(crate) fn with_store<T>(
        &self,
        op: impl FnOnce(&mut dyn SecretStore) -> Result<T>,
    ) -> Result<T> {
        self.access(|router| {
            if let Some(portable) = &mut router.portable {
                let (route, _marker) = portable.route().map_err(LocalizedMessage::new)?;
                match route {
                    Route::System => {}
                    Route::Unlocked => return op(&mut portable.vault),
                    Route::Locked | Route::Error => {
                        return Err(LocalizedMessage::new("vault.locked"))
                    }
                }
            }
            op(router.system.as_mut())
        })
    }

    pub(crate) fn read(&self, id: &str) -> Result<Option<Zeroizing<Vec<u8>>>> {
        self.with_store(|store| {
            store
                .get_secret(id)
                .map(|value| value.map(Zeroizing::new))
                .map_err(platform_error_to_localized)
        })
    }

    fn status(&self) -> Result<VaultStatus> {
        self.access(|r| Ok(r.status()))
    }

    pub(crate) fn uses_system(&self) -> bool {
        self.status().is_ok_and(|s| s.state == Route::System)
    }

    pub(crate) fn create(&self, password: &[u8]) -> Result<VaultStatus> {
        self.access(|r| {
            r.portable()?.activate(password, true)?;
            Ok(r.status())
        })
    }

    pub(crate) fn unlock(&self, password: &[u8]) -> Result<VaultStatus> {
        self.access(|r| {
            r.portable()?.activate(password, false)?;
            Ok(r.status())
        })
    }

    pub(crate) fn lock(&self) -> Result<VaultStatus> {
        self.access(|r| {
            r.portable()?.vault.lock();
            Ok(r.status())
        })
    }

    pub(crate) fn shutdown(&self) {
        // Invalidate all clones including already queued IPC jobs.
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub(crate) async fn blocking<T: Send + 'static>(
        &self,
        op: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let credentials = self.clone();
        tauri::async_runtime::spawn_blocking(move || op(&credentials))
            .await
            .map_err(|_| LocalizedMessage::new("crypto.store_unavailable"))?
    }
}

#[tauri::command]
pub(crate) async fn get_vault_status(credentials: State<'_, Credentials>) -> Result<VaultStatus> {
    credentials.blocking(Credentials::status).await
}

#[tauri::command]
pub(crate) async fn create_vault(
    credentials: State<'_, Credentials>,
    master_password: String,
) -> Result<VaultStatus> {
    let password = Zeroizing::new(master_password.into_bytes());
    credentials.blocking(move |c| c.create(&password)).await
}

#[tauri::command]
pub(crate) async fn unlock_vault(
    credentials: State<'_, Credentials>,
    master_password: String,
) -> Result<VaultStatus> {
    let password = Zeroizing::new(master_password.into_bytes());
    credentials.blocking(move |c| c.unlock(&password)).await
}

#[tauri::command]
pub(crate) async fn lock_vault(credentials: State<'_, Credentials>) -> Result<VaultStatus> {
    credentials.blocking(Credentials::lock).await
}
