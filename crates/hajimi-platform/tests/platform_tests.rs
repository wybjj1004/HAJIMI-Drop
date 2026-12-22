use hajimi_platform::{
    mock::MockPlatform, AutostartProvider, FileLockProbe, PlatformError, PlatformErrorKind,
    PlatformOperation, PlatformServices, SecretStore, TrashProvider,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn Error>>;

// Catches loss of object safety, composition, or thread-transfer bounds for executor injection.
#[test]
fn services_are_object_safe_and_usable_by_an_executor() -> TestResult {
    fn executor(platform: &mut dyn PlatformServices) -> Result<(), PlatformError> {
        let path = Path::new("virtual/report.txt");
        if platform.is_available(path)? {
            platform.move_to_trash(path)?;
        }
        platform.set_secret("account", b"test-only")?;
        assert_eq!(platform.get_secret("account")?, Some(b"test-only".to_vec()));
        platform.delete_secret("account")?;
        platform.set_autostart_enabled(true)?;
        assert!(platform.autostart_enabled()?);
        Ok(())
    }
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<MockPlatform>();
    let mut platform: Box<dyn PlatformServices> = Box::new(MockPlatform::default());
    executor(platform.as_mut())?;
    Ok(())
}

// Catches OS forwarding: these nonexistent paths must succeed and only record memory state.
#[test]
fn trash_records_exact_paths_without_requiring_a_real_file() -> TestResult {
    let mut platform = MockPlatform::default();
    let paths = [
        PathBuf::from("virtual/目录.txt"),
        PathBuf::from("virtual/folder"),
    ];
    for path in &paths {
        platform.move_to_trash(path)?;
    }
    assert_eq!(platform.trashed_paths(), paths);
    Ok(())
}

// Catches a failed trash call being recorded as successful or silently falling back to deletion.
#[test]
fn trash_failure_is_persistent_and_recoverable_without_recording_success() -> TestResult {
    let mut platform = MockPlatform::default();
    platform.set_failure(
        PlatformOperation::Trash,
        Some(PlatformErrorKind::PermissionDenied),
    );
    for _ in 0..2 {
        assert_eq!(
            platform.move_to_trash(Path::new("virtual/private.txt")),
            Err(PlatformError::new(
                PlatformOperation::Trash,
                PlatformErrorKind::PermissionDenied
            ))
        );
    }
    assert!(platform.trashed_paths().is_empty());
    platform.set_failure(PlatformOperation::Trash, None);
    platform.move_to_trash(Path::new("virtual/private.txt"))?;
    assert_eq!(
        platform.trashed_paths(),
        [PathBuf::from("virtual/private.txt")]
    );
    Ok(())
}

// Catches conflating a sharing lock (false) with a probe failure (Err), or global lock state.
#[test]
fn lock_state_is_per_path_and_probe_failures_are_distinct() -> TestResult {
    let mut platform = MockPlatform::default();
    let path = Path::new("virtual/locked.txt");
    assert!(platform.is_available(path)?);
    platform.set_locked(path, true);
    assert!(!platform.is_available(path)?);
    assert!(platform.is_available(Path::new("virtual/other.txt"))?);
    platform.set_failure(PlatformOperation::LockProbe, Some(PlatformErrorKind::Io));
    assert_eq!(
        platform.is_available(path),
        Err(PlatformError::new(
            PlatformOperation::LockProbe,
            PlatformErrorKind::Io
        ))
    );
    platform.set_failure(PlatformOperation::LockProbe, None);
    assert!(!platform.is_available(path)?);
    platform.set_locked(path, false);
    assert!(platform.is_available(path)?);
    Ok(())
}

// Catches lossy UTF-8 storage, empty credentials treated as missing, shared keys, and stale deletes.
#[test]
fn credentials_roundtrip_binary_overwrite_and_delete_idempotently() -> TestResult {
    let mut platform = MockPlatform::default();
    assert_eq!(platform.get_secret("one")?, None);
    platform.set_secret("one", &[0, 255, 42])?;
    platform.set_secret("two", &[])?;
    let mut copy = platform.get_secret("one")?.ok_or("missing credential")?;
    copy[0] = 99;
    assert_eq!(platform.get_secret("one")?, Some(vec![0, 255, 42]));
    assert_eq!(platform.get_secret("two")?, Some(vec![]));
    platform.set_secret("one", b"replacement")?;
    assert_eq!(platform.get_secret("one")?, Some(b"replacement".to_vec()));
    platform.delete_secret("one")?;
    platform.delete_secret("one")?;
    assert_eq!(platform.get_secret("one")?, None);
    assert_eq!(platform.get_secret("two")?, Some(vec![]));
    Ok(())
}

// Catches failure injection mutating credentials, returning None, or affecting unrelated operations.
#[test]
fn credential_failures_preserve_state_and_do_not_expose_values() -> TestResult {
    let mut platform = MockPlatform::default();
    platform.set_secret("private-reference", b"private-value")?;
    for operation in [
        PlatformOperation::SecretRead,
        PlatformOperation::SecretWrite,
        PlatformOperation::SecretDelete,
    ] {
        platform.set_failure(operation, Some(PlatformErrorKind::Unavailable));
        let error = match operation {
            PlatformOperation::SecretRead => platform.get_secret("private-reference").err(),
            PlatformOperation::SecretWrite => {
                platform.set_secret("private-reference", b"overwrite").err()
            }
            PlatformOperation::SecretDelete => platform.delete_secret("private-reference").err(),
            _ => return Err("unexpected test operation".into()),
        }
        .ok_or("fault ignored")?;
        assert_eq!(error.operation, operation);
        assert_eq!(error.kind, PlatformErrorKind::Unavailable);
        assert!(!format!("{error:?} {error}").contains("private-"));
        platform.set_autostart_enabled(true)?;
        platform.set_failure(operation, None);
        assert_eq!(
            platform.get_secret("private-reference")?,
            Some(b"private-value".to_vec())
        );
    }
    Ok(())
}

// Catches unsafe enabled-by-default behavior and set(false) acting as a toggle.
#[test]
fn autostart_defaults_to_disabled_and_sets_idempotently() -> TestResult {
    let mut platform = MockPlatform::default();
    assert!(!platform.autostart_enabled()?);
    for enabled in [true, true, false, false] {
        platform.set_autostart_enabled(enabled)?;
        assert_eq!(platform.autostart_enabled()?, enabled);
    }
    Ok(())
}

// Catches false success on autostart read/write errors or mutation before error return.
#[test]
fn autostart_failures_preserve_previous_state() -> TestResult {
    let mut platform = MockPlatform::default();
    platform.set_failure(
        PlatformOperation::AutostartWrite,
        Some(PlatformErrorKind::PermissionDenied),
    );
    assert!(platform.set_autostart_enabled(true).is_err());
    assert!(!platform.autostart_enabled()?);
    platform.set_failure(PlatformOperation::AutostartWrite, None);
    platform.set_autostart_enabled(true)?;
    platform.set_failure(
        PlatformOperation::AutostartRead,
        Some(PlatformErrorKind::Io),
    );
    assert_eq!(
        platform.autostart_enabled(),
        Err(PlatformError::new(
            PlatformOperation::AutostartRead,
            PlatformErrorKind::Io
        ))
    );
    platform.set_failure(PlatformOperation::AutostartRead, None);
    assert!(platform.autostart_enabled()?);
    Ok(())
}

// Catches process-wide globals leaking state or injected faults between tests/executors.
#[test]
fn mock_instances_do_not_share_state_or_faults() -> TestResult {
    let mut first = MockPlatform::default();
    first.set_secret("id", b"test")?;
    first.set_autostart_enabled(true)?;
    first.set_locked("virtual/file", true);
    first.set_failure(PlatformOperation::Trash, Some(PlatformErrorKind::Io));
    let mut second = MockPlatform::default();
    assert_eq!(second.get_secret("id")?, None);
    assert!(!second.autostart_enabled()?);
    assert!(second.is_available(Path::new("virtual/file"))?);
    second.move_to_trash(Path::new("virtual/file"))?;
    assert!(first.trashed_paths().is_empty());
    Ok(())
}

// Catches invalid references being accepted at the service boundary or echoed in diagnostics.
#[test]
fn invalid_inputs_fail_structurally_without_mutation() -> TestResult {
    let mut platform = MockPlatform::default();
    for id in ["", "private\0reference"] {
        assert_eq!(
            platform.set_secret(id, b"secret"),
            Err(PlatformError::new(
                PlatformOperation::SecretWrite,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            platform.get_secret(id),
            Err(PlatformError::new(
                PlatformOperation::SecretRead,
                PlatformErrorKind::InvalidInput
            ))
        );
        assert_eq!(
            platform.delete_secret(id),
            Err(PlatformError::new(
                PlatformOperation::SecretDelete,
                PlatformErrorKind::InvalidInput
            ))
        );
    }
    assert_eq!(
        platform.move_to_trash(Path::new("")),
        Err(PlatformError::new(
            PlatformOperation::Trash,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert_eq!(
        platform.is_available(Path::new("")),
        Err(PlatformError::new(
            PlatformOperation::LockProbe,
            PlatformErrorKind::InvalidInput
        ))
    );
    assert!(platform.trashed_paths().is_empty());
    Ok(())
}

fn placeholders(text: &str) -> BTreeSet<String> {
    text.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name.to_owned()))
        .collect()
}

fn locale_contract(
    value: &Value,
    prefix: &str,
    out: &mut BTreeMap<String, BTreeSet<String>>,
) -> TestResult {
    if let Some(object) = value.as_object() {
        for (key, child) in object {
            locale_contract(child, &format!("{prefix}/{key}"), out)?;
        }
    } else if prefix == "/_meta/schema_version" {
        assert!(value.is_u64());
        out.insert(prefix.to_owned(), BTreeSet::new());
    } else {
        let text = value.as_str().ok_or("locale leaf is not text")?;
        out.insert(prefix.to_owned(), placeholders(text));
    }
    Ok(())
}

// Catches any missing key or mismatched parameter across the entire built-in catalogs.
#[test]
fn full_locale_catalogs_have_identical_keys_and_parameters() -> TestResult {
    let mut catalogs = Vec::new();
    for source in [
        include_str!("../../../locales/en-US.json"),
        include_str!("../../../locales/zh-CN.json"),
    ] {
        let mut contract = BTreeMap::new();
        locale_contract(&serde_json::from_str(source)?, "", &mut contract)?;
        catalogs.push(contract);
    }
    assert_eq!(catalogs[0], catalogs[1]);
    for key in ["code", "name", "native_name", "schema_version"] {
        assert_eq!(
            catalogs[0].get(&format!("/_meta/{key}")),
            Some(&BTreeSet::new())
        );
    }
    assert_eq!(
        catalogs[0].get("/platform/operation_failed"),
        Some(&BTreeSet::from([
            "operation".to_owned(),
            "reason".to_owned()
        ]))
    );
    Ok(())
}

// Catches unstable operation/reason codes or accidentally embedding OS prose, paths, or secrets.
#[test]
fn all_errors_have_stable_keys_and_only_code_parameters() {
    for (operation, code) in [
        (PlatformOperation::Trash, "trash"),
        (PlatformOperation::SecretRead, "secret_read"),
        (PlatformOperation::SecretWrite, "secret_write"),
        (PlatformOperation::SecretDelete, "secret_delete"),
        (PlatformOperation::AutostartRead, "autostart_read"),
        (PlatformOperation::AutostartWrite, "autostart_write"),
        (PlatformOperation::LockProbe, "lock_probe"),
        (PlatformOperation::FileDialog, "file_dialog"),
        (PlatformOperation::ImageDecode, "image_decode"),
        (PlatformOperation::SendToRead, "sendto_read"),
        (PlatformOperation::SendToWrite, "sendto_write"),
        (PlatformOperation::ShortcutCreate, "shortcut_create"),
        (PlatformOperation::ClipboardWrite, "clipboard_write"),
        (PlatformOperation::FileProperties, "file_properties"),
        (PlatformOperation::Print, "print"),
        (PlatformOperation::OpenWith, "open_with"),
    ] {
        for (kind, reason) in [
            (PlatformErrorKind::Unavailable, "unavailable"),
            (
                PlatformErrorKind::ResourceManagerUnavailable,
                "resource_manager_unavailable",
            ),
            (PlatformErrorKind::PermissionDenied, "permission_denied"),
            (PlatformErrorKind::InvalidInput, "invalid_input"),
            (PlatformErrorKind::Io, "io"),
        ] {
            let error = PlatformError::new(operation, kind);
            assert_eq!(error.key(), "platform.operation_failed");
            assert_eq!(
                error.params(),
                BTreeMap::from([("operation", code), ("reason", reason)])
            );
            assert_eq!(error.to_string(), "platform.operation_failed");
            let _: &dyn Error = &error;
        }
    }
}
