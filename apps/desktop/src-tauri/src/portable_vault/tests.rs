use super::{PortableVault, VaultError, VaultState, VAULT_FILE};
use hajimi_core::Zeroizing;
use hajimi_platform::{PlatformErrorKind, PlatformOperation, SecretStore};
use std::{fs, io, os::windows::fs::OpenOptionsExt, path::PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> io::Result<Self> {
        // `WindowsFs` binds every ancestor and rejects a path whose spelling differs
        // from `GetFinalPathNameByHandleW` (including a temp-dir junction or 8.3 alias).
        // Keep the synthetic fixture under Cargo's package build tree rather than the
        // ambient runner temp path, whose spelling may be an 8.3 alias/reparse chain.
        let root = PathBuf::from(env!("OUT_DIR")).join(format!(
            "hajimi-便携库-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }

    fn file(&self) -> PathBuf {
        self.0.join(VAULT_FILE)
    }

    fn vault(&self) -> PortableVault {
        PortableVault::new(&self.0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const MASTER: &[u8] = b"synthetic-vault-master";
const ID: &str = "test_ref.one-42";
const BINARY: &[u8] = b"\0\xffsynthetic-binary\x80\0";

// Avoid rendering even synthetic payloads in assertion diagnostics.
fn check(store: &dyn SecretStore, id: &str, expected: Option<&[u8]>) -> TestResult {
    let actual = store.get_secret(id)?.map(Zeroizing::new);
    assert!(actual.as_ref().map(|bytes| bytes.as_slice()) == expected);
    Ok(())
}

#[test]
fn binary_and_empty_values_survive_lock_reopen_copy_and_idempotent_delete() -> TestResult {
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    assert_eq!(vault.state()?, VaultState::Missing);
    assert_eq!(vault.unlock(MASTER), Err(VaultError::Missing));
    assert!(!dir.file().exists());
    vault.create(MASTER)?;
    assert_eq!(vault.state()?, VaultState::Unlocked);
    check(&vault, ID, None)?;
    vault.set_secret(ID, BINARY)?;
    vault.set_secret("empty", &[])?;
    vault.lock();
    vault.lock();
    assert_eq!(vault.state()?, VaultState::Locked);
    for (err, op) in [
        (vault.get_secret(ID).err(), PlatformOperation::SecretRead),
        (
            vault.set_secret(ID, &[]).err(),
            PlatformOperation::SecretWrite,
        ),
        (
            vault.delete_secret(ID).err(),
            PlatformOperation::SecretDelete,
        ),
    ] {
        assert!(err.is_some_and(|e| e.operation == op && e.kind == PlatformErrorKind::Unavailable));
    }
    let copy = dir.0.join("copy");
    fs::create_dir(&copy)?;
    fs::copy(dir.file(), copy.join(VAULT_FILE))?;
    let mut copied = PortableVault::new(&copy);
    copied.unlock(MASTER)?;
    check(&copied, ID, Some(BINARY))?;
    check(&copied, "empty", Some(&[]))?;
    copied.set_secret(ID, &[])?;
    check(&copied, ID, Some(&[]))?;
    copied.delete_secret(ID)?;
    let before = fs::read(copy.join(VAULT_FILE))?;
    copied.delete_secret(ID)?;
    assert!(fs::read(copy.join(VAULT_FILE))? == before);
    copied.lock();
    copied.unlock(MASTER)?;
    check(&copied, ID, None)?;
    check(&copied, "empty", Some(&[]))?;
    vault.unlock(MASTER)?;
    check(&vault, ID, Some(BINARY))
}

#[test]
fn no_overwrite_no_leaks_and_fresh_randomness_on_each_save() -> TestResult {
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    vault.create(MASTER)?;
    vault.set_secret(ID, BINARY)?;
    let first = fs::read(dir.file())?;
    vault.set_secret(ID, BINARY)?;
    let second = fs::read(dir.file())?;
    assert!(first[18..34] == second[18..34]);
    assert!(first[34..58] != second[34..58]);
    let mut other = dir.vault();
    assert_eq!(other.create(MASTER), Err(VaultError::AlreadyExists));
    assert_eq!(other.unlock(b"different"), Err(VaultError::Authentication));
    assert_eq!(other.state()?, VaultState::Locked);
    assert!(other.get_secret(ID).is_err());
    assert!(fs::read(dir.file())? == second);
    let err = other.set_secret(ID, BINARY).err().ok_or("locked write")?;
    let diagnostic = format!("{vault:?} {err:?} {err} {:?}", err.params());
    for marker in [MASTER, ID.as_bytes(), b"synthetic-binary", b"hajimi-"] {
        assert!(!second.windows(marker.len()).any(|w| w == marker));
        assert!(!diagnostic
            .as_bytes()
            .windows(marker.len())
            .any(|w| w == marker));
    }
    assert_eq!(fs::read_dir(&dir.0)?.count(), 1);
    other.unlock(MASTER)?;
    check(&other, ID, Some(BINARY))?;
    let fresh_root = dir.0.join("fresh");
    fs::create_dir(&fresh_root)?;
    PortableVault::new(&fresh_root).create(MASTER)?;
    let fresh = fs::read(fresh_root.join(VAULT_FILE))?;
    assert!(fresh[18..34] != first[18..34]);
    Ok(())
}

#[test]
fn validates_password_reference_and_value_before_mutation() -> TestResult {
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    for invalid in [&[][..], &[0; 1025]] {
        assert_eq!(vault.create(invalid), Err(VaultError::InvalidPassword));
        assert!(!dir.file().exists());
    }
    vault.create(MASTER)?;
    let longest = "a".repeat(128);
    let maximum = Zeroizing::new(vec![42; 2560]);
    vault.set_secret(&longest, &maximum)?;
    let before = fs::read(dir.file())?;
    for invalid in ["", "a\0b", "a/b", "中文", &"a".repeat(129)] {
        assert!(vault.get_secret(invalid).is_err());
        assert!(vault.set_secret(invalid, &[]).is_err());
        assert!(vault.delete_secret(invalid).is_err());
    }
    assert!(vault.set_secret(&longest, &[1; 2561]).is_err());
    check(&vault, &longest, Some(&maximum))?;
    vault.lock();
    for invalid in [&[][..], &[0; 1025]] {
        assert_eq!(vault.unlock(invalid), Err(VaultError::InvalidPassword));
        assert_eq!(vault.state()?, VaultState::Locked);
    }
    assert!(fs::read(dir.file())? == before);
    Ok(())
}

#[test]
fn rejects_bad_header_costs_and_oversized_file_before_unlocking() -> TestResult {
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    vault.create(MASTER)?;
    vault.lock();
    let valid = fs::read(dir.file())?;
    assert!(valid.starts_with(b"HJVLT\x01\x00\x01\x00\x00\x00\x00\x00\x03\x00\x00\x00\x01"));
    for offset in [0, 5, 6, 10, 14, 17] {
        let mut bad = valid.clone();
        bad[offset] ^= 0xff;
        fs::write(dir.file(), &bad)?;
        assert!(matches!(
            vault.unlock(MASTER),
            Err(VaultError::InvalidFormat | VaultError::UnsupportedVersion)
        ));
        assert!(fs::read(dir.file())? == bad);
    }
    fs::write(dir.file(), &valid[..57])?;
    assert_eq!(vault.unlock(MASTER), Err(VaultError::InvalidFormat));
    fs::File::create(dir.file())?.set_len(1_048_577)?;
    assert_eq!(vault.unlock(MASTER), Err(VaultError::TooLarge));
    assert_eq!(vault.create(MASTER), Err(VaultError::AlreadyExists));
    assert_eq!(fs::metadata(dir.file())?.len(), 1_048_577);
    Ok(())
}

#[test]
fn header_payload_and_tag_damage_fail_closed_and_allow_retry() -> TestResult {
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    vault.create(MASTER)?;
    vault.set_secret(ID, BINARY)?;
    vault.lock();
    let original = fs::read(dir.file())?;
    for offset in [34, 58, original.len() - 1] {
        let mut damaged = original.clone();
        damaged[offset] ^= 1;
        fs::write(dir.file(), &damaged)?;
        assert_eq!(vault.unlock(MASTER), Err(VaultError::Authentication));
        assert!(vault.get_secret(ID).is_err());
        assert!(vault.set_secret(ID, &[]).is_err());
        assert!(fs::read(dir.file())? == damaged);
    }
    fs::write(dir.file(), original)?;
    vault.unlock(MASTER)?;
    check(&vault, ID, Some(BINARY))
}

#[test]
fn blocked_atomic_publish_rolls_back_set_and_delete_then_can_retry() -> TestResult {
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    vault.create(MASTER)?;
    vault.set_secret(ID, BINARY)?;
    let before = fs::read(dir.file())?;
    // Readable for verification but not shareable for rename/replace.
    let hold = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(dir.file())?;
    assert!(vault.set_secret(ID, &[]).is_err());
    assert!(vault.delete_secret(ID).is_err());
    check(&vault, ID, Some(BINARY))?;
    assert!(fs::read(dir.file())? == before);
    assert_eq!(fs::read_dir(&dir.0)?.count(), 1);
    drop(hold);
    vault.lock();
    vault.unlock(MASTER)?;
    check(&vault, ID, Some(BINARY))?;
    vault.delete_secret(ID)?;
    check(&vault, ID, None)
}

#[test]
fn missing_replaced_or_modified_file_cannot_be_recreated_or_overwritten() -> TestResult {
    let dir = Fixture::new()?;
    let mut vault = dir.vault();
    vault.create(MASTER)?;
    vault.set_secret(ID, BINARY)?;
    let file = dir.file();
    let original = fs::read(&file)?;
    let saved = dir.0.join("saved");
    fs::rename(&file, &saved)?;
    assert!(vault.set_secret(ID, &[]).is_err());
    assert!(vault.delete_secret(ID).is_err());
    assert!(vault.get_secret(ID).is_err());
    assert!(!file.exists());
    fs::copy(&saved, &file)?;
    assert!(vault.set_secret(ID, &[]).is_err());
    assert!(fs::read(&file)? == original);
    fs::remove_file(&file)?;
    fs::rename(&saved, &file)?;
    let mut changed = original.clone();
    changed[58] ^= 1;
    fs::write(&file, &changed)?;
    assert!(vault.delete_secret(ID).is_err());
    assert!(fs::read(&file)? == changed);
    fs::write(&file, original)?;
    check(&vault, ID, Some(BINARY))
}

#[test]
fn second_unlocked_session_cannot_undo_a_committed_update() -> TestResult {
    let dir = Fixture::new()?;
    let mut current = dir.vault();
    current.create(MASTER)?;
    let mut stale = dir.vault();
    stale.unlock(MASTER)?;
    current.set_secret(ID, BINARY)?;
    assert_eq!(stale.state(), Err(VaultError::Changed));
    assert!(stale.set_secret(ID, &[]).is_err());
    check(&current, ID, Some(BINARY))
}

#[test]
fn rejects_unsafe_roots_redirects_directory_targets_and_hard_links() -> TestResult {
    let dir = Fixture::new()?;
    for invalid in [
        r"relative",
        r"\\invalid\share",
        r"\\?\C:\invalid",
        r"\\.\NUL",
        r"\??\C:\invalid",
    ] {
        let mut vault = PortableVault::new(std::path::Path::new(invalid));
        assert_eq!(vault.create(MASTER), Err(VaultError::UnsafePath));
        assert_eq!(vault.unlock(MASTER), Err(VaultError::UnsafePath));
    }
    let real = dir.0.join("real");
    fs::create_dir(&real)?;
    let result = std::process::Command::new("cmd.exe")
        .current_dir(&dir.0)
        .args(["/d", "/c", "mklink", "/J", "link", "real"])
        .output()?;
    assert!(result.status.success());
    let mut redirected = PortableVault::new(&dir.0.join("link"));
    assert_eq!(redirected.create(MASTER), Err(VaultError::UnsafePath));
    assert_eq!(redirected.unlock(MASTER), Err(VaultError::UnsafePath));
    assert_eq!(fs::read_dir(&real)?.count(), 0);
    fs::remove_dir(dir.0.join("link"))?;
    fs::create_dir(dir.file())?;
    assert!(dir.vault().create(MASTER).is_err());
    assert!(dir.vault().unlock(MASTER).is_err());
    fs::remove_dir(dir.file())?;
    let mut vault = dir.vault();
    vault.create(MASTER)?;
    let before = fs::read(dir.file())?;
    let alias = real.join("alias");
    fs::hard_link(dir.file(), &alias)?;
    assert!(vault.set_secret(ID, BINARY).is_err());
    assert!(dir.vault().unlock(MASTER).is_err());
    assert!(fs::read(alias)? == before);
    Ok(())
}

#[test]
fn bounded_decoder_rejects_ambiguous_or_truncated_records() {
    use super::format::decode;
    for invalid in [
        &b"\0"[..],                  // truncated count
        b"\x01\x01",                 // 257 entries
        b"\0\0x",                    // trailing data
        b"\0\x01\x81\0\0",           // identifier > 128
        b"\0\x01\x01\x0a\x01a",      // value > 2560
        b"\0\x01\x01\0\x02ab",       // short value
        b"\0\x01\x01\0\0\xff",       // invalid UTF-8
        b"\0\x01\x01\0\0/",          // invalid reference
        b"\0\x02\x01\0\0a\x01\0\0a", // duplicate
    ] {
        assert!(decode(invalid).is_err());
    }
    assert!(decode(b"\0\x01\x01\0\0a").is_ok());
}

#[test]
fn write_lock_conflict_is_not_reported_as_an_existing_vault() -> TestResult {
    let dir = Fixture::new()?;
    let guard = dir.0.join(".hajimi-vault-write.lock");
    fs::File::create_new(&guard)?;
    let mut vault = dir.vault();
    assert_eq!(vault.create(MASTER), Err(VaultError::Io));
    assert_eq!(vault.state()?, VaultState::Missing);
    assert!(guard.is_file());
    Ok(())
}

#[test]
fn full_vault_roundtrips_and_refuses_an_extra_entry_without_data_loss() -> TestResult {
    use super::format::Cipher;
    let dir = Fixture::new()?;
    let ids: Vec<_> = (0..256).map(|n| format!("{n:0128}")).collect();
    let value = Zeroizing::new(vec![0x80; 2560]);
    let entries = ids
        .iter()
        .map(|id| (id.as_str(), value.as_slice()))
        .collect();
    let bytes = Cipher::new(MASTER)?.seal(&entries)?;
    assert_eq!(bytes.len(), 688_972);
    fs::write(dir.file(), &bytes)?;
    let mut vault = dir.vault();
    vault.unlock(MASTER)?;
    assert_eq!(vault.set(ID, BINARY), Err(VaultError::TooLarge));
    check(&vault, &ids[255], Some(&value))?;
    assert!(fs::read(dir.file())? == bytes);
    vault.set(&ids[0], BINARY)?;
    check(&vault, &ids[0], Some(BINARY))
}

#[test]
fn decoding_enforces_size_limits_independently_of_file_io() {
    use super::format::{decode, Cipher};
    let oversized = vec![0; 688_973];
    assert!(matches!(
        Cipher::open(MASTER, &oversized),
        Err(VaultError::TooLarge)
    ));
    assert!(matches!(decode(&oversized), Err(VaultError::TooLarge)));
}
