use super::*;
use hajimi_platform::{
    mock::MockPlatform,
    vault_paths::{VAULT_FILE, WRITE_LOCK},
};
use std::fs;

type Test = std::result::Result<(), Box<dyn std::error::Error>>;
struct Fixture(DataPaths);

impl Fixture {
    fn new(mode: Mode) -> io::Result<Self> {
        let root = std::env::current_exe()?.with_file_name(format!(
            "s703b-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        Ok(Self(DataPaths::new(mode, root)?))
    }

    fn open(&self) -> Credentials {
        Credentials::new(&self.0, MockPlatform::default())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0.root);
    }
}

fn blocked(store: &Credentials, key: &str) -> Test {
    let status = store.status().map_err(|e| e.key)?;
    assert_eq!(status.state, Route::Error);
    assert_eq!(status.error_key, Some(key));
    assert_eq!(
        store.read("fixture").err(),
        Some(LocalizedMessage::new(key))
    );
    assert_eq!(
        store
            .with_store::<()>(|_| panic!("unexpected store access"))
            .err(),
        Some(LocalizedMessage::new(key))
    );
    assert_eq!(
        store.create(b"fixture").err(),
        Some(LocalizedMessage::new(key))
    );
    assert_eq!(
        store.unlock(b"fixture").err(),
        Some(LocalizedMessage::new(key))
    );
    Ok(())
}

#[test]
fn installed_and_legacy_use_system_until_explicit_portable_activation() -> Test {
    for mode in [Mode::Installed, Mode::Portable] {
        let f = Fixture::new(mode.clone())?;
        let store = f.open();
        let status = store.status().map_err(|e| e.key)?;
        assert_eq!(status.portable_mode, mode == Mode::Portable);
        assert_eq!(status.state, Route::System);
        if mode == Mode::Installed {
            for result in [
                store.create(b"fixture"),
                store.unlock(b"fixture"),
                store.lock(),
            ] {
                assert_eq!(
                    result.err(),
                    Some(LocalizedMessage::new("vault.portable_only"))
                );
            }
        } else {
            for invalid in [&[][..], &[7; MAX_PASSWORD_BYTES + 1]] {
                assert_eq!(
                    store.create(invalid).err(),
                    Some(LocalizedMessage::new("vault.password_length"))
                );
            }
            assert_eq!(
                store.unlock(b"fixture").err(),
                Some(LocalizedMessage::new("vault.not_enabled"))
            );
        }
        store
            .with_store(|s| {
                s.set_secret("fixture", b"system")
                    .map_err(platform_error_to_localized)
            })
            .map_err(|e| e.key)?;
        assert!(store
            .read("fixture")
            .map_err(|e| e.key)?
            .is_some_and(|s| s.as_slice() == b"system"));
        assert_eq!(fs::read_dir(&f.0.root)?.count(), 0);
        if mode == Mode::Portable {
            store.create(b"fixture").map_err(|e| e.key)?;
            assert!(store.read("fixture").map_err(|e| e.key)?.is_none());
            store
                .with_store(|s| {
                    s.set_secret("fixture", b"different")
                        .map_err(platform_error_to_localized)
                })
                .map_err(|e| e.key)?;
            store
                .with_store(|s| {
                    s.delete_secret("fixture")
                        .map_err(platform_error_to_localized)
                })
                .map_err(|e| e.key)?;
            store
                .access(|r| {
                    assert!(r
                        .system
                        .get_secret("fixture")
                        .map_err(platform_error_to_localized)?
                        .map(Zeroizing::new)
                        .is_some_and(|s| s.as_slice() == b"system"));
                    Ok(())
                })
                .map_err(|e| e.key)?;
        }
    }
    Ok(())
}

#[test]
fn orphan_bad_marker_and_disappearing_pair_never_enable_system_or_recreation() -> Test {
    let f = Fixture::new(Mode::Portable)?;
    let vault = f.0.root.join(VAULT_FILE);
    let marker = f.0.root.join(VAULT_MARKER);
    let store = f.open();
    fs::write(&vault, b"keep")?;
    blocked(&store, "vault.marker_invalid")?;
    blocked(&f.open(), "vault.marker_invalid")?;
    fs::write(&marker, [0; MARKER.len()])?;
    blocked(&f.open(), "vault.marker_invalid")?;
    assert!(fs::read(&marker)? == [0; MARKER.len()]);
    fs::remove_file(&marker)?;
    fs::create_dir(&marker)?;
    blocked(&f.open(), "vault.marker_invalid")?;
    fs::remove_dir(&marker)?;
    fs::write(&marker, MARKER)?;
    let alias = f.0.root.join("alias");
    fs::hard_link(&marker, &alias)?;
    blocked(&f.open(), "vault.marker_invalid")?;
    assert_eq!(fs::read(&vault)?, b"keep");
    fs::remove_file(&alias)?;
    fs::remove_file(&vault)?;
    blocked(&f.open(), "vault.missing")?;
    let before_removal = f.open();
    fs::remove_file(&marker)?;
    blocked(&store, "vault.marker_invalid")?;
    blocked(&before_removal, "vault.marker_invalid")?;
    assert_eq!(fs::read_dir(&f.0.root)?.count(), 0);
    Ok(())
}

#[test]
fn successful_route_keeps_marker_bound_until_store_operation_finishes() -> Test {
    let f = Fixture::new(Mode::Portable)?;
    let store = f.open();
    store.create(b"fixture").map_err(|e| e.key)?;
    let marker = f.0.root.join(VAULT_MARKER);
    store
        .with_store(|_| {
            assert!(fs::remove_file(&marker).is_err());
            Ok(())
        })
        .map_err(|e| e.key)?;
    fs::remove_file(&marker)?;
    blocked(&store, "vault.marker_invalid")?;
    Ok(())
}

#[test]
fn failed_creation_leaves_durable_intent_and_never_retries_over_missing_vault() -> Test {
    let f = Fixture::new(Mode::Portable)?;
    let store = f.open();
    fs::write(f.0.root.join(WRITE_LOCK), b"busy")?;
    assert_eq!(
        store.create(b"fixture").err(),
        Some(LocalizedMessage::new("vault.unavailable"))
    );
    fs::remove_file(f.0.root.join(WRITE_LOCK))?;
    assert_eq!(fs::read(f.0.root.join(VAULT_MARKER))?, MARKER);
    blocked(&store, "vault.missing")?;
    blocked(&f.open(), "vault.missing")?;
    assert!(!f.0.root.join(VAULT_FILE).exists());
    Ok(())
}

#[test]
fn failed_marker_publication_cannot_create_a_vault_or_resume_system_access() -> Test {
    let f = Fixture::new(Mode::Portable)?;
    let store = f.open();
    assert!(std::process::Command::new("icacls.exe")
        .arg(&f.0.root)
        .args(["/deny", "*S-1-1-0:(WD)"])
        .output()?
        .status
        .success());
    assert_eq!(
        store.create(b"fixture").err(),
        Some(LocalizedMessage::new("vault.marker_failed"))
    );
    blocked(&store, "vault.marker_invalid")?;
    assert_eq!(fs::read_dir(&f.0.root)?.count(), 0);
    Ok(())
}

#[test]
fn removal_corruption_and_failed_unlock_keep_the_original_and_require_reauthentication() -> Test {
    let f = Fixture::new(Mode::Portable)?;
    let store = f.open();
    let vault = f.0.root.join(VAULT_FILE);
    let marker = f.0.root.join(VAULT_MARKER);
    store.create(b"fixture").map_err(|e| e.key)?;
    let original = fs::read(&vault)?;
    assert_eq!(
        store.create(b"fixture").err(),
        Some(LocalizedMessage::new("vault.already_enabled"))
    );
    fs::remove_file(&marker)?;
    blocked(&store, "vault.marker_invalid")?;
    fs::write(&marker, MARKER)?;
    assert_eq!(store.status().map_err(|e| e.key)?.state, Route::Locked);
    assert_eq!(
        store.unlock(b"wrong").err(),
        Some(LocalizedMessage::new("vault.authentication"))
    );
    store.unlock(b"fixture").map_err(|e| e.key)?;
    let mut damaged = original.clone();
    let end = damaged.last_mut().ok_or("empty vault")?;
    *end ^= 1;
    fs::write(&vault, &damaged)?;
    assert_eq!(
        store.read("fixture").err(),
        Some(LocalizedMessage::new("vault.changed"))
    );
    assert_eq!(
        store.unlock(b"fixture").err(),
        Some(LocalizedMessage::new("vault.authentication"))
    );
    assert_eq!(
        store.create(b"fixture").err(),
        Some(LocalizedMessage::new("vault.already_enabled"))
    );
    assert!(fs::read(&vault)? == damaged);
    fs::write(&vault, &original)?;
    store.unlock(b"fixture").map_err(|e| e.key)?;
    fs::remove_file(&vault)?;
    blocked(&store, "vault.missing")?;
    assert!(!vault.exists());
    Ok(())
}
