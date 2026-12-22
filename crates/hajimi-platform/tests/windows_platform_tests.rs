#![cfg(windows)]
#![allow(unsafe_code)] // Test-only Win32 inspection of uniquely owned Run values.

use hajimi_platform::{
    windows::WindowsPlatform, AutostartProvider, FileLockProbe, PlatformError, PlatformErrorKind,
    PlatformOperation, PlatformServices, SecretStore, TrashProvider,
};
use std::{
    error::Error,
    fs::{self, OpenOptions},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::*,
    },
};

type TestResult = Result<(), Box<dyn Error>>;
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
// Registry transactions lock the Run key, not just our unique value; serialize only these fixtures.
static RUN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
// 修改点(S6-05): 加入原子递增序号避免同纳秒注册表值名/凭据名碰撞
static UNIQUE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn unique() -> String {
    format!(
        "HAJIMI-Drop-S2-02-test-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        UNIQUE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn platform(name: &str) -> Result<WindowsPlatform, PlatformError> {
    WindowsPlatform::new(
        name,
        Path::new(r"C:\HAJIMI test\应用.exe"),
        &[
            "--test-only".into(),
            "with space".into(),
            "".into(),
            "a\"b\\".into(),
        ],
    )
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(unique());
        fs::create_dir(&p).unwrap_or_else(|e| panic!("test temp: {e}"));
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.exists() {
            assert!(fs::remove_dir_all(&self.0).is_ok(), "test temp cleanup");
        }
    }
}
// Only constructed after proving the unique credential is absent; armed before any write.
struct SecretGuard {
    platform: WindowsPlatform,
    id: String,
}
impl Drop for SecretGuard {
    fn drop(&mut self) {
        assert!(
            self.platform.delete_secret(&self.id).is_ok(),
            "test credential cleanup"
        );
        assert!(
            matches!(self.platform.get_secret(&self.id), Ok(None)),
            "test credential remains"
        );
    }
}
struct RunGuard {
    name: String,
}
impl Drop for RunGuard {
    fn drop(&mut self) {
        run_delete(&self.name);
        assert!(run_read(&self.name).is_none(), "test Run value remains");
    }
}
fn run_read(name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
    let name = wide(name);
    let mut kind = REG_VALUE_TYPE(0);
    let mut bytes = vec![0; 4096];
    let mut len = bytes.len() as u32;
    // SAFETY: all buffers are live and correctly sized; only the supplied unique test value is read.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN,
            PCWSTR(name.as_ptr()),
            RRF_RT_ANY | RRF_NOEXPAND,
            Some(&mut kind),
            Some(bytes.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return None;
    }
    assert_eq!(code, ERROR_SUCCESS);
    bytes.truncate(len as usize);
    Some((kind, bytes))
}
fn run_write(name: &str, command: &str, kind: REG_VALUE_TYPE) {
    let name = wide(name);
    let data: Vec<u8> = wide(command).iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut key = HKEY::default();
    // SAFETY: bounded UTF-16 inputs and output handle; only HKCU is opened.
    unsafe {
        assert_eq!(
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN,
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None
            ),
            ERROR_SUCCESS
        );
        let code = RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, kind, Some(&data));
        let _ = RegCloseKey(key);
        assert_eq!(code, ERROR_SUCCESS);
    }
}
fn run_delete(name: &str) {
    let name = wide(name);
    let mut key = HKEY::default();
    // SAFETY: scoped handle, only a unique value owned by this test is deleted, never the key.
    unsafe {
        let code = RegOpenKeyExW(HKEY_CURRENT_USER, RUN, 0, KEY_SET_VALUE, &mut key);
        if code == ERROR_FILE_NOT_FOUND {
            return;
        }
        assert_eq!(code, ERROR_SUCCESS);
        let code = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
        let _ = RegCloseKey(key);
        assert!(code == ERROR_SUCCESS || code == ERROR_FILE_NOT_FOUND);
    }
}

// Catches non-exclusive probes, create/truncate flags, and leaked handles.
#[test]
fn exclusive_probe_observes_contention_and_releases_without_mutation() -> TestResult {
    fn send_sync<T: Send + Sync + PlatformServices>() {}
    send_sync::<WindowsPlatform>();
    let temp = Temp::new();
    let path = temp.0.join("锁🔒.txt");
    fs::write(&path, b"untouched")?;
    let p = platform(&unique())?;
    let handle = OpenOptions::new().write(true).share_mode(0).open(&path)?;
    assert!(!p.is_available(&path)?);
    drop(handle);
    assert!(p.is_available(&path)?);
    let shared_reader = OpenOptions::new().read(true).open(&path)?;
    assert!(!p.is_available(&path)?);
    drop(shared_reader);
    assert!(p.is_available(&path)?);
    assert_eq!(fs::read(&path)?, b"untouched");
    fs::rename(&path, temp.0.join("released"))?;
    println!("isolation: exclusive=false; closed=true; content unchanged; handle released");
    Ok(())
}
// Catches false/true swallowing non-contention failures and accidental file creation.
#[test]
fn probe_errors_are_structured_and_missing_paths_are_not_created() -> TestResult {
    let temp = Temp::new();
    let path = temp.0.join("missing");
    let p = platform(&unique())?;
    let error = p.is_available(&path).err().ok_or("expected probe error")?;
    assert_eq!(error.operation, PlatformOperation::LockProbe);
    assert_eq!(error.kind, PlatformErrorKind::Io);
    assert!(!path.exists());
    assert_eq!(
        p.is_available(&temp.0).err().map(|e| e.kind),
        Some(PlatformErrorKind::PermissionDenied)
    );
    for path in [Path::new(""), Path::new("private\0path")] {
        assert_eq!(
            p.is_available(path),
            Err(PlatformError::new(
                PlatformOperation::LockProbe,
                PlatformErrorKind::InvalidInput
            ))
        );
    }
    Ok(())
}
// Catches no-op trash and directory handling; never uses existing user files.
#[test]
fn recycle_own_unicode_file_and_nonempty_directory() -> TestResult {
    let temp = Temp::new();
    let mut p = platform(&unique())?;
    let file = temp.0.join("回收🔒.txt");
    fs::write(&file, b"S2-02 disposable fixture")?;
    p.move_to_trash(&file)?;
    assert!(!file.exists());
    let dir = temp.0.join("回收目录");
    fs::create_dir(&dir)?;
    fs::write(dir.join("child.txt"), b"S2-02 disposable fixture")?;
    p.move_to_trash(&dir)?;
    assert!(!dir.exists());
    println!("isolation: own file and directory recycled; no recycle-bin emptying");
    Ok(())
}
// Catches permanent-delete fallback, error suppression and invalid path forwarding.
#[test]
fn recycle_failure_preserves_locked_source_and_reports_missing_input() -> TestResult {
    let temp = Temp::new();
    let path = temp.0.join("locked-source.txt");
    fs::write(&path, b"preserve")?;
    let mut p = platform(&unique())?;
    let handle = OpenOptions::new().read(true).share_mode(0).open(&path)?;
    assert!(p.move_to_trash(&path).is_err());
    drop(handle);
    assert_eq!(fs::read(&path)?, b"preserve");
    assert!(p.move_to_trash(&temp.0.join("absent")).is_err());
    for path in [
        Path::new(""),
        Path::new("private\0path"),
        Path::new("relative.txt"),
    ] {
        assert_eq!(
            p.move_to_trash(path),
            Err(PlatformError::new(
                PlatformOperation::Trash,
                PlatformErrorKind::InvalidInput
            ))
        );
    }
    println!("isolation: failed recycle retained own source byte-for-byte");
    Ok(())
}
// Catches binary/empty loss, missing/delete semantics, OS storage no-op, namespace isolation, and cleanup leaks.
#[test]
fn credentials_roundtrip_binary_empty_and_cleanup_even_on_unwind() -> TestResult {
    let id = format!("{}.secret_1", unique());
    let p = platform(&unique())?;
    assert!(p.get_secret(&id)?.is_none());
    {
        let mut guard = SecretGuard {
            platform: p,
            id: id.clone(),
        };
        guard.platform.set_secret(&id, &[0, 255, 1, 0])?;
        assert_eq!(
            platform(&unique())?.get_secret(&id)?,
            Some(vec![0, 255, 1, 0])
        );
        // P1-04: verify the OS Credential Manager stores under mandatory HAJIMI-Drop:<id> prefix, never raw <id>.
        {
            use windows::Win32::Security::Credentials::{
                CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
            };
            let prefixed = wide(&format!("HAJIMI-Drop:{id}"));
            let mut ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: terminated UTF-16 target name and valid output pointer.
            unsafe {
                CredReadW(PCWSTR(prefixed.as_ptr()), CRED_TYPE_GENERIC, 0, &mut ptr)?;
                assert!(!ptr.is_null());
                CredFree(ptr.cast());
            }
            let raw = wide(&id);
            let mut raw_ptr: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: raw unprefixed name must not have been written.
            assert!(
                unsafe { CredReadW(PCWSTR(raw.as_ptr()), CRED_TYPE_GENERIC, 0, &mut raw_ptr) }
                    .is_err()
            );
        }
        guard.platform.set_secret(&id, &[])?;
        assert_eq!(guard.platform.get_secret(&id)?, Some(vec![]));
        guard.platform.delete_secret(&id)?;
        guard.platform.delete_secret(&id)?;
        assert_eq!(guard.platform.get_secret(&id)?, None);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let mut guard = guard;
            guard
                .platform
                .set_secret(&guard.id.clone(), b"test-only")
                .unwrap_or_else(|_| panic!("test write"));
            panic!("intentional cleanup test");
        }));
        assert!(result.is_err());
    }
    assert_eq!(platform(&unique())?.get_secret(&id)?, None);
    println!("isolation: unique credential absent after success and intentional unwind");
    Ok(())
}
// Catches invalid/oversize/cross-namespace FFI inputs and reference/payload leakage.
#[test]
fn credential_validation_errors_do_not_disclose_reference_or_payload() -> TestResult {
    let mut p = platform(&unique())?;
    for id in [
        "".to_owned(),
        "private\0reference".to_owned(),
        "git:https://github.com".to_owned(),
        "../private".to_owned(),
        "private/凭据🔒".to_owned(),
        "private secret".to_owned(),
        "x".repeat(129),
        "x".repeat(32768),
    ] {
        for (op, err) in [
            (PlatformOperation::SecretRead, p.get_secret(&id).err()),
            (
                PlatformOperation::SecretWrite,
                p.set_secret(&id, b"private-payload").err(),
            ),
            (PlatformOperation::SecretDelete, p.delete_secret(&id).err()),
        ] {
            let e = err.ok_or("missing validation")?;
            assert_eq!(e.operation, op);
            assert_eq!(e.kind, PlatformErrorKind::InvalidInput);
            assert_eq!(e.to_string(), "platform.operation_failed");
            assert!(!format!("{e:?}").contains("private"));
        }
    }
    let id = unique();
    assert!(p.get_secret(&id)?.is_none());
    let guard = SecretGuard {
        platform: p,
        id: id.clone(),
    };
    let mut guard = guard;
    guard.platform.set_secret(&id, &vec![0xA5; 2560])?;
    let e = guard
        .platform
        .set_secret(&id, &vec![0; 2561])
        .err()
        .ok_or("missing size validation")?;
    assert_eq!(e.kind, PlatformErrorKind::InvalidInput);
    assert_eq!(guard.platform.get_secret(&id)?, Some(vec![0xA5; 2560]));
    Ok(())
}
// Catches unsafe quoting, stale state, toggle semantics and leftover actual autostart.
#[test]
fn autostart_is_exact_owned_command_and_cleans_on_unwind() -> TestResult {
    let _serial = RUN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let name = format!("{}-自启🔒", unique());
    assert!(run_read(&name).is_none());
    let guard = RunGuard { name: name.clone() };
    let mut p = platform(&name)?;
    assert!(!p.autostart_enabled()?);
    for enabled in [true, true, false, false] {
        p.set_autostart_enabled(enabled)?;
        assert_eq!(p.autostart_enabled()?, enabled);
        if enabled {
            let (kind, bytes) = run_read(&name).ok_or("missing Run value")?;
            assert_eq!(kind, REG_SZ);
            // 修改点(S6-02): 按 rust 1.93 Clippy 要求改为 as_chunks::<2>()
            let actual = String::from_utf16(
                &bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect::<Vec<_>>(),
            )?;
            assert_eq!(actual, "\"C:\\HAJIMI test\\应用.exe\" \"--test-only\" \"with space\" \"\" \"a\\\"b\\\\\"\0");
        } else {
            assert!(run_read(&name).is_none());
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = guard;
        p.set_autostart_enabled(true)
            .unwrap_or_else(|_| panic!("test enable"));
        panic!("intentional cleanup test");
    }));
    assert!(result.is_err());
    assert!(run_read(&name).is_none());
    println!("isolation: unique HKCU Run value absent after success and intentional unwind");
    Ok(())
}
// Catches deleting/overwriting a same-name foreign command or treating it as enabled.
#[test]
fn autostart_refuses_foreign_values_without_overwriting_or_deleting() -> TestResult {
    let _serial = RUN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let name = unique();
    assert!(run_read(&name).is_none());
    let _guard = RunGuard { name: name.clone() };
    let mut p = platform(&name)?;
    p.set_autostart_enabled(true)?;
    let (_, owned_bytes) = run_read(&name).ok_or("missing owned fixture")?;
    let owned = String::from_utf16(
        &owned_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect::<Vec<_>>(),
    )?;
    let owned = owned.trim_end_matches('\0');
    for (command, kind) in [
        ("\"C:\\foreign.exe\" --not-ours".to_owned(), REG_SZ),
        (owned.replace("--test-only", "--fake-only"), REG_SZ),
        (owned.to_owned(), REG_EXPAND_SZ),
    ] {
        run_write(&name, &command, kind);
        let original = run_read(&name);
        assert!(!p.autostart_enabled()?);
        for enabled in [true, false] {
            let e = p
                .set_autostart_enabled(enabled)
                .err()
                .ok_or("foreign ownership ignored")?;
            assert_eq!(e.operation, PlatformOperation::AutostartWrite);
            assert_eq!(e.kind, PlatformErrorKind::Unavailable);
            assert_eq!(run_read(&name), original);
        }
    }
    println!("isolation: own synthetic foreign value preserved; guard removes only test fixture");
    Ok(())
}
// Catches Run value default-name writes, exe injection, relative commands and NUL truncation.
#[test]
fn autostart_configuration_rejects_invalid_and_overlong_commands() {
    let good = Path::new(r"C:\App\app.exe");
    for name in ["", "bad\0name", "!unsafe", "*unsafe"] {
        assert!(WindowsPlatform::new(name, good, &[]).is_err());
    }
    for exe in [
        Path::new("relative.exe"),
        Path::new(""),
        Path::new("C:\\bad\"app.exe"),
        Path::new("C:\\bad\0app.exe"),
    ] {
        assert!(WindowsPlatform::new(&unique(), exe, &[]).is_err());
    }
    assert!(WindowsPlatform::new(&unique(), good, &["bad\0arg".into()]).is_err());
    assert!(WindowsPlatform::new(&unique(), good, &["x".repeat(260)]).is_err());
}

// Catches COM initialization on the caller thread (RPC_E_CHANGED_MODE in an MTA).
#[test]
fn recycle_works_from_mta_caller_without_changing_its_apartment() -> TestResult {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    struct Mta;
    impl Drop for Mta {
        fn drop(&mut self) {
            // SAFETY: balances the successful initialization on this test thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
    // SAFETY: test harness thread; successful initialization is balanced by Mta.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
    let _mta = Mta;
    let temp = Temp::new();
    let path = temp.0.join("mta-recycle.txt");
    fs::write(&path, b"S2-02 disposable MTA fixture")?;
    platform(&unique())?.move_to_trash(&path)?;
    assert!(!path.exists());
    // SAFETY: reinitialize same thread to verify its MTA remains intact; balance S_OK/S_FALSE alike.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
    let _second_init = Mta;
    Ok(())
}

// P1-09c: Read-only files must return Ok(true) when idle, Ok(false) when exclusively locked,
// and reparse points (junctions) must never be followed.
#[test]
fn lock_probe_allows_idle_readonly_file_detects_exclusive_lock_and_rejects_junction() -> TestResult
{
    let temp = Temp::new();
    let path = temp.0.join("readonly.txt");
    fs::write(&path, b"readonly-body")?;
    let mut perms = fs::metadata(&path)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms)?;

    // Ensure read-only attribute is cleared before Temp::drop cleans up.
    struct ClearReadonly(PathBuf);
    impl Drop for ClearReadonly {
        fn drop(&mut self) {
            if let Ok(meta) = fs::metadata(&self.0) {
                let mut p = meta.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                p.set_readonly(false);
                let _ = fs::set_permissions(&self.0, p);
            }
        }
    }
    let _clear = ClearReadonly(path.clone());

    let p = platform(&unique())?;
    assert!(p.is_available(&path)?);

    // An exclusive reader/holder denies FILE_SHARE_READ, so is_available must report Ok(false).
    let exclusive = OpenOptions::new().read(true).share_mode(0).open(&path)?;
    assert!(!p.is_available(&path)?);
    drop(exclusive);
    assert!(p.is_available(&path)?);

    // Junction (reparse point) must be rejected without traversing it.
    let real_dir = temp.0.join("real");
    fs::create_dir(&real_dir)?;
    let junction = temp.0.join("junction");
    let status = std::process::Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction.to_string_lossy(),
            &real_dir.to_string_lossy(),
        ])
        .status()?;
    assert!(status.success(), "mklink /J failed");
    let err = p
        .is_available(&junction)
        .err()
        .ok_or("expected junction rejection")?;
    assert_eq!(err.operation, PlatformOperation::LockProbe);
    assert_eq!(err.kind, PlatformErrorKind::Unavailable);
    Ok(())
}
