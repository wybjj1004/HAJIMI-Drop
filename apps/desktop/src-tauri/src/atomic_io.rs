//! Shared atomic file persistence with reparse-point defense, PID+counter temp naming,
//! durable flush/sync, and Win32 `MoveFileExW` atomic replace.

use crate::paths::entry;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Atomically writes `bytes` to `path`, creating or replacing an existing regular file.
/// Refuses UNC/device paths, reparse-point parents/targets, and non-file existing targets.
pub(crate) fn write_atomic_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_checked(path, bytes, true, |_| Ok(()))
}

/// Atomically creates a new file at `path`, failing if `path` already exists.
/// Refuses UNC/device paths and reparse-point parents/targets.
#[cfg(windows)]
pub(crate) fn write_atomic_create_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_checked(path, bytes, false, |_| Ok(()))
}

/// Run the caller's revision check after staging and syncing, immediately before
/// publication. Return its receipt only if publication succeeds.
pub(crate) fn write_atomic_checked<T>(
    path: &Path,
    bytes: &[u8],
    replace_existing: bool,
    before_publish: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    #[cfg(windows)]
    if crate::paths::is_unsafe_local_path(path) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }

    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    if !entry(parent)?.is_some_and(|meta| meta.is_dir()) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    check_target(path, replace_existing)?;

    let temp = temp_path_in(parent);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }

    let publish_result = check_target(path, replace_existing)
        .and_then(|()| before_publish(&temp))
        .and_then(|receipt| publish_temp(&temp, path, replace_existing).map(|()| receipt));
    if publish_result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    publish_result
}

fn check_target(path: &Path, replace_existing: bool) -> io::Result<()> {
    match entry(path)? {
        Some(_) if !replace_existing => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Some(meta) if !meta.is_file() => Err(io::Error::from(io::ErrorKind::InvalidInput)),
        _ => Ok(()),
    }
}

fn temp_path_in(parent: &Path) -> PathBuf {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".hajimi-atomic-{}-{seq}.tmp", std::process::id()))
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn publish_temp(temp: &Path, target: &Path, replace_existing: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
    let target_wide: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
    let flags = if replace_existing {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    } else {
        MOVEFILE_WRITE_THROUGH
    };
    // SAFETY: both UTF-16 buffers are NUL-terminated and live for the duration of MoveFileExW.
    if unsafe { MoveFileExW(temp_wide.as_ptr(), target_wide.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_temp(temp: &Path, target: &Path, replace_existing: bool) -> io::Result<()> {
    if replace_existing {
        fs::rename(temp, target)
    } else {
        fs::hard_link(temp, target)?;
        let _ = fs::remove_file(temp);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> io::Result<Self> {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "hajimi-atomic-io-{label}-{}-{stamp}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn has_temp_files(dir: &Path) -> io::Result<bool> {
        for entry in fs::read_dir(dir)? {
            let name = entry?.file_name();
            if name.to_string_lossy().ends_with(".tmp") {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[test]
    fn write_atomic_replace_creates_and_overwrites_cleanly() -> io::Result<()> {
        let dir = TempDir::new("replace")?;
        let target = dir.0.join("config.json");

        write_atomic_replace(&target, br#"{"v":1}"#)?;
        assert_eq!(fs::read(&target)?, br#"{"v":1}"#);
        assert!(!has_temp_files(&dir.0)?);

        write_atomic_replace(&target, br#"{"v":2}"#)?;
        assert_eq!(fs::read(&target)?, br#"{"v":2}"#);
        assert!(!has_temp_files(&dir.0)?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn checked_replace_refuses_disappeared_file() -> io::Result<()> {
        let dir = TempDir::new("missing")?;
        let target = dir.0.join("vault");
        write_atomic_create_new(&target, b"first")?;
        fs::remove_file(&target)?;
        let result = write_atomic_checked(&target, b"second", true, |_| fs::metadata(&target));
        assert!(result.is_err());
        assert!(!target.exists());
        assert!(!has_temp_files(&dir.0)?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn checked_replace_refuses_another_revision() -> io::Result<()> {
        let dir = TempDir::new("changed")?;
        let target = dir.0.join("vault");
        write_atomic_create_new(&target, b"first")?;
        write_atomic_replace(&target, b"other")?;
        let result = write_atomic_checked(&target, b"second", true, |temp| {
            assert!(fs::read(temp)? == b"second");
            if fs::read(&target)? != b"first" {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        });
        assert!(result.is_err());
        assert!(fs::read(&target)? == b"other");
        assert!(!has_temp_files(&dir.0)?);
        Ok(())
    }

    #[test]
    fn write_atomic_refuses_directory_target_without_orphan_temp() -> io::Result<()> {
        let dir = TempDir::new("dir-target")?;
        let subdir = dir.0.join("occupied");
        fs::create_dir(&subdir)?;

        let err = write_atomic_replace(&subdir, b"payload")
            .err()
            .ok_or_else(|| io::Error::other("directory target accepted"))?;
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!has_temp_files(&dir.0)?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn write_atomic_create_new_refuses_existing_and_cleans_temp() -> io::Result<()> {
        let dir = TempDir::new("create-new")?;
        let target = dir.0.join("slot.json");

        write_atomic_create_new(&target, b"first")?;
        assert_eq!(fs::read(&target)?, b"first");

        let err = write_atomic_create_new(&target, b"second")
            .err()
            .ok_or_else(|| io::Error::other("existing target overwritten"))?;
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target)?, b"first");
        assert!(!has_temp_files(&dir.0)?);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn write_atomic_refuses_reparse_point_parent_and_target() -> io::Result<()> {
        let dir = TempDir::new("reparse")?;
        let real_dir = dir.0.join("real");
        let junction_dir = dir.0.join("link");
        fs::create_dir(&real_dir)?;

        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction_dir)
            .arg(&real_dir)
            .status()?;
        assert!(status.success(), "mklink /J must succeed");

        let via_junction = junction_dir.join("settings.json");
        let err = write_atomic_replace(&via_junction, b"{}")
            .err()
            .ok_or_else(|| io::Error::other("reparse parent accepted"))?;
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!real_dir.join("settings.json").exists());
        assert!(!has_temp_files(&real_dir)?);

        // Targeting the junction itself must also fail closed without leaving temp files.
        let err = write_atomic_replace(&junction_dir, b"{}")
            .err()
            .ok_or_else(|| io::Error::other("reparse target accepted"))?;
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!has_temp_files(&dir.0)?);

        // Clean up the junction before TempDir drop.
        let _ = fs::remove_dir(&junction_dir);
        Ok(())
    }
}
