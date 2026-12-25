use super::{format::MAX_FILE_BYTES, Result, VaultError};
use crate::{atomic_io::write_atomic_checked, paths};
use hajimi_core::fs_ops::{FsPlatform, NodeKind};
use hajimi_platform::{is_unsafe_external_path, windows_fs::WindowsFs};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::windows::fs::OpenOptionsExt,
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

/// Only bound local regular files; the platform also rejects hard links, aliases,
/// unapproved streams, cloud placeholders and reparse points in any ancestor.
fn check_path(path: &Path) -> Result<()> {
    if !path.is_absolute() || is_unsafe_external_path(path) {
        return Err(VaultError::UnsafePath);
    }
    Ok(())
}

pub(super) fn exists(path: &Path) -> Result<bool> {
    check_path(path)?;
    match WindowsFs::new().inspect(path) {
        Ok(meta) if meta.kind == NodeKind::File => Ok(true),
        Ok(_) => Err(VaultError::UnsafePath),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) struct Snapshot {
    identity: Vec<u8>,
    pub(super) bytes: Vec<u8>,
}

impl Snapshot {
    pub(super) fn read(path: &Path) -> Result<Self> {
        check_path(path)?;
        let fs = WindowsFs::new();
        let meta = fs.inspect(path)?;
        if meta.kind != NodeKind::File {
            return Err(VaultError::UnsafePath);
        }
        if meta.size > MAX_FILE_BYTES as u64 {
            return Err(VaultError::TooLarge);
        }
        let file = fs.open_read(path, &meta)?;
        let mut bytes = Vec::with_capacity(meta.size as usize);
        file.take(meta.size + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != meta.size {
            return Err(VaultError::Changed);
        }
        Ok(Self {
            identity: meta.identity,
            bytes,
        })
    }

    pub(super) fn verify(&self, path: &Path) -> Result<()> {
        let found = Self::read(path)?;
        if found.identity != self.identity || found.bytes != self.bytes {
            return Err(VaultError::Changed);
        }
        Ok(())
    }

    pub(super) fn publish(path: &Path, bytes: Vec<u8>, old: Option<&Self>) -> Result<Self> {
        let parent = path.parent().ok_or(VaultError::UnsafePath)?;
        let fs = WindowsFs::new();
        let dir = fs.inspect(parent)?;
        let _held = fs.bind_ancestors(&[(parent.to_owned(), dir.identity)])?;
        if paths::is_unsafe_local_path(path) {
            return Err(VaultError::UnsafePath);
        }
        // Serialize the last revision check and rename across cooperating processes.
        // Exclusive creation never opens an existing file; Windows cleans up on exit.
        let _writer = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(parent.join(hajimi_platform::vault_paths::WRITE_LOCK))
            .map_err(|_| VaultError::Io)?;
        let identity = write_atomic_checked(path, &bytes, old.is_some(), |temp| {
            let changed = |_| io::Error::from(io::ErrorKind::InvalidData);
            let staged = Self::read(temp).map_err(changed)?;
            if staged.bytes != bytes {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if let Some(expected) = old {
                expected.verify(path).map_err(changed)?;
            }
            Ok(staged.identity)
        })?;
        Ok(Self { identity, bytes })
    }
}
