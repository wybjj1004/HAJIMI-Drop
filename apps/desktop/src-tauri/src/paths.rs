use std::{
    env, fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Portable,
    Installed,
}

#[derive(Debug, Clone)]
pub struct DataPaths {
    pub mode: Mode,
    pub root: PathBuf,
    pub profile: PathBuf,
    pub history: PathBuf,
    pub locales: PathBuf,
    pub webview: PathBuf,
}

impl DataPaths {
    pub fn discover() -> io::Result<Self> {
        let roaming = env::var_os("APPDATA").map(PathBuf::from);
        resolve(&env::current_exe()?, roaming.as_deref())
    }

    pub(crate) fn new(mode: Mode, root: PathBuf) -> io::Result<Self> {
        let webview = root.join("webview");
        if entry(&webview)?.is_some_and(|m| !m.is_dir()) {
            return Err(ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            mode,
            profile: root.join("profile.json"),
            history: root.join("history.sqlite"),
            locales: root.join("locales"),
            webview,
            root,
        })
    }
}

// A junction or symlink must not redirect startup writes to a different tree.
pub(crate) fn entry(path: &Path) -> io::Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(windows)]
    let redirected = meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    #[cfg(not(windows))]
    let redirected = meta.is_symlink();
    if redirected {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(Some(meta))
}

/// Returns `true` if `path` is a UNC/network/device path (`hajimi_platform::is_unsafe_external_path`)
/// or traverses/targets a Win32 reparse point (symlink / directory junction).
#[cfg(windows)]
pub(crate) fn is_unsafe_local_path(path: &Path) -> bool {
    if hajimi_platform::is_unsafe_external_path(path) {
        return true;
    }
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() || ancestor.parent().is_none() {
            continue;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 => {
                return true;
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return true,
        }
    }
    false
}

fn probe(root: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    options
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    for index in 0..32 {
        let path = root.join(format!(".hajimi-{}-{index}.tmp", std::process::id()));
        let mut file = match options.open(&path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        #[cfg(not(windows))]
        fs::remove_file(path)?;
        return file.write_all(&[0]);
    }
    Err(ErrorKind::AlreadyExists.into())
}

fn resolve(exe: &Path, appdata: Option<&Path>) -> io::Result<DataPaths> {
    let bin = exe
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or(ErrorKind::InvalidInput)?;
    let explicit = entry(&bin.join("portable.flag"))?.is_some_and(|m| m.is_file());
    let data = bin.join("data");
    let existing = entry(&data)?;
    if explicit && existing.is_none() {
        fs::create_dir(&data)?;
    }
    if explicit || existing.is_some_and(|m| m.is_dir()) {
        match probe(&data) {
            Ok(()) => return DataPaths::new(Mode::Portable, data),
            Err(e)
                if !explicit
                    && matches!(
                        e.kind(),
                        ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
                    ) =>
            {
                #[cfg(windows)]
                if hajimi_platform::vault_paths::has_evidence(&data)? {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }

    let root = appdata
        .filter(|p| p.is_absolute())
        .ok_or(ErrorKind::InvalidInput)?
        .join("HAJIMI-Drop");
    if entry(&root)?.is_none() {
        fs::create_dir_all(&root)?;
    }
    probe(&root)?;
    DataPaths::new(Mode::Installed, root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(test: impl FnOnce(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
        let base = std::env::current_exe()?.with_file_name(format!(
            "s4-01-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&base)?;
        let bin = base.join("工具 目录");
        let roaming = base.join("Roaming");
        fs::create_dir(&bin)?;
        fs::create_dir(&roaming)?;
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| test(&bin, &roaming)));
        fs::remove_dir_all(base)?;
        match result {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    #[test]
    fn s5_r4_local_metadata_errors_are_unsafe() -> io::Result<()> {
        fixture(|dir, _| {
            assert!(!is_unsafe_local_path(&dir.join("not-created.json")));
            assert!(is_unsafe_local_path(&dir.join("invalid\0name")));
            Ok(())
        })
    }

    #[test]
    fn writable_exe_directory_alone_does_not_select_portable() -> io::Result<()> {
        fixture(|bin, roaming| {
            let paths = resolve(&bin.join("app.exe"), Some(roaming))?;
            assert_eq!(paths.mode, Mode::Installed);
            let root = roaming.join("HAJIMI-Drop");
            assert_eq!(paths.root, root);
            assert_eq!(paths.profile, root.join("profile.json"));
            assert_eq!(paths.history, root.join("history.sqlite"));
            assert_eq!(paths.locales, root.join("locales"));
            assert_eq!(paths.webview, root.join("webview"));
            assert_eq!(fs::read_dir(root)?.count(), 0);
            assert_eq!(fs::read_dir(bin)?.count(), 0);
            Ok(())
        })
    }

    #[test]
    fn flag_creates_data_without_appdata() -> io::Result<()> {
        fixture(|bin, _| {
            fs::write(bin.join("portable.flag"), "keep")?;
            let paths = resolve(&bin.join("app.exe"), None)?;
            assert_eq!(paths.mode, Mode::Portable);
            assert_eq!(paths.root, bin.join("data"));
            assert_eq!(fs::read_dir(&paths.root)?.count(), 0);
            assert_eq!(fs::read(bin.join("portable.flag"))?, b"keep");
            Ok(())
        })
    }

    #[test]
    fn existing_data_wins_and_probe_never_overwrites() -> io::Result<()> {
        fixture(|bin, roaming| {
            let data = bin.join("data");
            fs::create_dir(&data)?;
            let collision = data.join(format!(".hajimi-{}-0.tmp", std::process::id()));
            fs::write(&collision, "keep")?;
            fs::write(data.join("profile.json"), "profile")?;
            fs::write(data.join("history.sqlite"), "ledger")?;
            let paths = resolve(&bin.join("app.exe"), Some(roaming))?;
            assert_eq!(paths.mode, Mode::Portable);
            assert_eq!(paths.root, data);
            assert_eq!(fs::read(paths.profile)?, b"profile");
            assert_eq!(fs::read(paths.history)?, b"ledger");
            assert_eq!(fs::read(collision)?, b"keep");
            assert_eq!(fs::read_dir(data)?.count(), 3);
            assert_eq!(fs::read_dir(roaming)?.count(), 0);
            Ok(())
        })
    }

    #[test]
    fn blocked_webview_directory_does_not_redirect_portable_state() -> io::Result<()> {
        fixture(|bin, roaming| {
            fs::create_dir(bin.join("data"))?;
            fs::write(bin.join("data/webview"), "keep")?;
            assert!(resolve(&bin.join("app.exe"), Some(roaming)).is_err());
            assert_eq!(fs::read(bin.join("data/webview"))?, b"keep");
            assert_eq!(fs::read_dir(roaming)?.count(), 0);
            Ok(())
        })
    }

    #[test]
    fn explicit_portable_failure_never_falls_back() -> io::Result<()> {
        fixture(|bin, roaming| {
            fs::write(bin.join("portable.flag"), [])?;
            fs::write(bin.join("data"), "keep")?;
            assert!(resolve(&bin.join("app.exe"), Some(roaming)).is_err());
            assert_eq!(fs::read(bin.join("data"))?, b"keep");
            assert_eq!(fs::read_dir(roaming)?.count(), 0);
            Ok(())
        })
    }

    #[test]
    fn marker_directory_and_data_file_do_not_enable_portable() -> io::Result<()> {
        fixture(|bin, roaming| {
            fs::create_dir(bin.join("portable.flag"))?;
            assert_eq!(
                resolve(&bin.join("app.exe"), Some(roaming))?.mode,
                Mode::Installed
            );
            fs::remove_dir(bin.join("portable.flag"))?;
            fs::write(bin.join("data"), "keep")?;
            let paths = resolve(&bin.join("app.exe"), Some(roaming))?;
            assert_eq!(paths.mode, Mode::Installed);
            assert_eq!(fs::read(bin.join("data"))?, b"keep");
            Ok(())
        })
    }

    #[cfg(windows)]
    #[test]
    fn vault_evidence_prevents_implicit_read_only_data_fallback() -> io::Result<()> {
        for name in ["credentials.hjvault", "credentials.hjvault.enabled"] {
            fixture(|bin, roaming| {
                let data = bin.join("data");
                fs::create_dir(&data)?;
                fs::write(data.join(name), [])?;
                assert!(std::process::Command::new("icacls.exe")
                    .arg(&data)
                    .args(["/deny", "*S-1-1-0:(WD)"])
                    .output()?
                    .status
                    .success());
                assert!(resolve(&bin.join("app.exe"), Some(roaming)).is_err());
                assert_eq!(fs::read_dir(roaming)?.count(), 0);
                Ok(())
            })?;
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn denied_create_only_allows_implicit_fallback() -> io::Result<()> {
        fixture(|bin, roaming| {
            let data = bin.join("data");
            fs::create_dir(&data)?;
            fs::write(data.join("profile.json"), "keep")?;
            // Deny only FILE_ADD_FILE on this disposable directory, without inheritance.
            let acl = std::process::Command::new("icacls.exe")
                .arg(&data)
                .args(["/deny", "*S-1-1-0:(WD)"])
                .output()?;
            assert!(acl.status.success());
            let exe = bin.join("app.exe");
            assert_eq!(resolve(&exe, Some(roaming))?.mode, Mode::Installed);
            fs::write(bin.join("portable.flag"), [])?;
            assert!(
                matches!(resolve(&exe, Some(roaming)), Err(e) if e.kind() == ErrorKind::PermissionDenied)
            );
            assert_eq!(fs::read(data.join("profile.json"))?, b"keep");
            Ok(())
        })
    }

    #[cfg(windows)]
    #[test]
    fn data_junction_cannot_redirect_portable_writes() -> io::Result<()> {
        fixture(|bin, roaming| {
            let link = std::process::Command::new("cmd.exe")
                .current_dir(bin)
                .args(["/d", "/c", "mklink", "/J", "data", "..\\Roaming"])
                .output()?;
            assert!(link.status.success());
            assert!(resolve(&bin.join("app.exe"), Some(roaming)).is_err());
            assert_eq!(fs::read_dir(roaming)?.count(), 0);
            fs::remove_dir(bin.join("data"))?;
            Ok(())
        })
    }

    #[test]
    fn never_resolves_against_working_directory() -> io::Result<()> {
        fixture(|bin, roaming| {
            assert!(resolve(Path::new("app.exe"), Some(roaming)).is_err());
            for invalid in [None, Some(Path::new("")), Some(Path::new("relative"))] {
                assert!(resolve(&bin.join("app.exe"), invalid).is_err());
            }
            fs::write(roaming.join("HAJIMI-Drop"), "keep")?;
            assert!(resolve(&bin.join("app.exe"), Some(roaming)).is_err());
            assert_eq!(fs::read(roaming.join("HAJIMI-Drop"))?, b"keep");
            Ok(())
        })
    }

    #[cfg(windows)]
    #[test]
    fn preserves_unpaired_utf16() -> io::Result<()> {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        fixture(|bin, _| {
            let dir = bin.join(OsString::from_wide(&[0xd801]));
            fs::create_dir(&dir)?;
            fs::create_dir(dir.join("data"))?;
            assert_eq!(resolve(&dir.join("app.exe"), None)?.root, dir.join("data"));
            Ok(())
        })
    }
}
