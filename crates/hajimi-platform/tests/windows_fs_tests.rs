#![cfg(windows)]
#![allow(unsafe_code)] // Test-only documented Win32 alias/reparse inspection on private fixtures.
use hajimi_core::fs_ops::{move_path, FsPlatform, MoveMode, NoCancellation};
use hajimi_platform::windows_fs::WindowsFs;
use std::{
    error::Error,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
// 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒目录碰撞
static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let p = std::env::current_exe()?.with_file_name(format!(
            "HAJIMI-Drop-S2-06-native-{}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
            FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p)?;
        Ok(Self(p))
    }
    fn p(&self, s: &str) -> PathBuf {
        self.0.join(s)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn native_identity_and_verified_directory_publish() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/data"), b"verified")?;
    let p = WindowsFs::new();
    let a = p.inspect(&f.p("source/data"))?;
    assert!(a.identity.len() >= 20);
    move_path(
        &p,
        &f.p("source"),
        &f.p("target"),
        MoveMode::AtomicRename,
        &mut NoCancellation,
    )?;
    assert_eq!(p.inspect(&f.p("target/data"))?.identity, a.identity);
    assert_eq!(fs::read(f.p("target/data"))?, b"verified");
    assert!(!f.p("source").exists());
    Ok(())
}
#[test]
fn native_copy_verified_then_conditional_source_removal() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"copy")?;
    let p = WindowsFs::new();
    move_path(
        &p,
        &f.p("source"),
        &f.p("target"),
        MoveMode::CopyVerified,
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(f.p("target"))?, b"copy");
    assert!(!f.p("source").exists());
    Ok(())
}

#[test]
fn real_archive_three_formats_and_directory_copy() -> Result<(), Box<dyn Error>> {
    use hajimi_core::{archive, ArchiveFormat};
    let f = Fixture::new()?;
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/data"), b"archive")?;
    let p = WindowsFs::new();
    for (i, format) in [
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZip,
        ArchiveFormat::TarGz,
    ]
    .into_iter()
    .enumerate()
    {
        let a = f.p(&format!("a{i}"));
        let out = f.p(&format!("out{i}"));
        archive::compress(&p, &f.p("source"), &a, format, &mut NoCancellation)?;
        archive::extract(&p, &a, &out, &mut NoCancellation)?;
        assert_eq!(fs::read(out.join("source/data"))?, b"archive");
    }
    move_path(
        &p,
        &f.p("source"),
        &f.p("copy"),
        MoveMode::CopyVerified,
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(f.p("copy/data"))?, b"archive");
    Ok(())
}

#[test]
fn alias_stream_hardlink_and_bound_ancestor_rejections() -> Result<(), Box<dyn Error>> {
    use std::io::Read;
    let f = Fixture::new()?;
    fs::create_dir(f.p("parent"))?;
    fs::write(f.p("parent/data"), b"data")?;
    let p = WindowsFs::new();
    let m = p.inspect(&f.p("parent/data"))?;
    let mut held = p.open_read(&f.p("parent/data"), &m)?;
    assert!(fs::rename(f.p("parent"), f.p("moved")).is_err());
    assert!(fs::write(f.p("parent/data"), b"evil").is_err());
    let mut b = Vec::new();
    held.read_to_end(&mut b)?;
    assert_eq!(b, b"data");
    drop(held);
    fs::hard_link(f.p("parent/data"), f.p("alias"))?;
    assert!(p.inspect(&f.p("alias")).is_err());
    fs::remove_file(f.p("alias"))?;
    fs::write(f.p("parent/data:secret"), b"ads")?;
    assert!(p.inspect(&f.p("parent/data")).is_err());
    assert!(p.inspect(&f.p("parent/data:secret")).is_err());
    for path in [
        f.p("parent/data."),
        f.p("parent/NUL"),
        PathBuf::from("\\\\.\\C:"),
    ] {
        assert!(p.inspect(&path).is_err());
    }
    Ok(())
}
#[test]
fn publish_conflict_manifest_tamper_and_cleanup_keep_foreign_entries() -> Result<(), Box<dyn Error>>
{
    use hajimi_core::fs_ops::{manifest, Entry, OwnedArtifacts};
    use std::io::Write;
    let f = Fixture::new()?;
    let p = WindowsFs::new();
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/a"), b"a")?;
    let expected = manifest(&p, &f.p("source")).map_err(|e| format!("{e:?}"))?;
    fs::write(f.p("source/new"), b"new")?;
    assert!(p
        .rename_noreplace(&f.p("source"), &f.p("target"), &expected)
        .is_err());
    assert!(f.p("source/new").exists());
    assert!(!f.p("target").exists());
    fs::remove_file(f.p("source/new"))?;
    let expected = manifest(&p, &f.p("source")).map_err(|e| format!("{e:?}"))?;
    fs::create_dir(f.p("target"))?;
    assert!(p
        .rename_noreplace(&f.p("source"), &f.p("target"), &expected)
        .is_err());
    assert!(f.p("source/a").exists());
    let mut own = OwnedArtifacts::new(&p);
    own.create_dir(&f.p("owned"))?;
    own.create_file(&f.p("owned/a"))?.write_all(b"a")?;
    fs::write(f.p("owned/foreign"), b"foreign")?;
    assert_eq!(own.cleanup().len(), 1);
    assert_eq!(fs::read(f.p("owned/foreign"))?, b"foreign");
    fs::write(f.p("src"), b"copy")?;
    fs::write(f.p("copy"), b"copy")?;
    let source = manifest(&p, &f.p("src")).map_err(|e| format!("{e:?}"))?;
    let copy = manifest(&p, &f.p("copy")).map_err(|e| format!("{e:?}"))?;
    fs::write(f.p("copy"), b"evil")?;
    assert!(p
        .remove_source_file_checked(
            &f.p("src"),
            &source.entries[std::path::Path::new("")],
            &f.p("copy"),
            &copy.entries[std::path::Path::new("")]
        )
        .is_err());
    assert!(f.p("src").exists());
    let old = p.inspect(&f.p("src"))?;
    fs::rename(f.p("src"), f.p("old"))?;
    fs::write(f.p("src"), b"replacement")?;
    assert!(p
        .remove_file_checked(
            &f.p("src"),
            &Entry {
                metadata: old,
                sha256: None
            }
        )
        .is_err());
    assert_eq!(fs::read(f.p("src"))?, b"replacement");
    Ok(())
}

#[test]
fn leaf_short_alias_is_rejected() -> Result<(), Box<dyn Error>> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{core::PCWSTR, Win32::Storage::FileSystem::GetShortPathNameW};
    let f = Fixture::new()?;
    let long = f.p("long distinctive filename.txt");
    fs::write(&long, b"alias")?;
    let wide: Vec<_> = long.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut short = [0u16; 512];
    // SAFETY: terminated input and live bounded UTF16 output buffer.
    let n = unsafe { GetShortPathNameW(PCWSTR(wide.as_ptr()), Some(&mut short)) } as usize;
    assert!(n > 0 && n < short.len());
    let alias = PathBuf::from(String::from_utf16(&short[..n])?);
    if alias != long {
        assert!(
            WindowsFs::new().inspect(&alias).is_err(),
            "leaf 8.3 alias accepted"
        );
    } else {
        eprintln!("8.3 names unavailable for fixture; leaf alias native creation not exercised");
    }
    Ok(())
}

#[test]
fn native_faults_never_delete_source_or_foreign_owned_objects() -> Result<(), Box<dyn Error>> {
    use hajimi_core::fs_ops::{Checkpoint, FsErrorKind};
    for fault in [
        Checkpoint::CopyChunk,
        Checkpoint::BeforeVerify,
        Checkpoint::BeforePublish,
        Checkpoint::BeforeSourceRemove,
        Checkpoint::BeforeEntryRemove,
    ] {
        let f = Fixture::new()?;
        fs::create_dir(f.p("source"))?;
        fs::write(f.p("source/a"), b"a")?;
        fs::write(f.p("source/b"), b"b")?;
        let p = WindowsFs::new();
        let mut control = |point, _s: &std::path::Path, _t: &std::path::Path| {
            if point == fault {
                Err(FsErrorKind::Io)
            } else {
                Ok(())
            }
        };
        let e = move_path(
            &p,
            &f.p("source"),
            &f.p("target"),
            MoveMode::CopyVerified,
            &mut control,
        )
        .err()
        .ok_or("expected injected failure")?;
        assert!(f.p("source/a").exists());
        assert!(f.p("source/b").exists());
        if matches!(
            fault,
            Checkpoint::BeforeSourceRemove | Checkpoint::BeforeEntryRemove
        ) {
            assert!(e.committed);
            assert_eq!(fs::read(f.p("target/a"))?, b"a");
        } else {
            assert!(!e.committed);
            assert!(!f.p("target").exists());
        }
    }
    Ok(())
}
#[test]
fn junction_is_rejected_without_following_target() -> Result<(), Box<dyn Error>> {
    use std::process::Command;
    let f = Fixture::new()?;
    fs::create_dir(f.p("real"))?;
    fs::write(f.p("real/data"), b"untouched")?;
    let output = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(f.p("junction"))
        .arg(f.p("real"))
        .output()?;
    if !output.status.success() {
        return Err("fixture junction creation unsupported; no permissions modified".into());
    }
    assert!(WindowsFs::new().inspect(&f.p("junction")).is_err());
    assert!(WindowsFs::new().inspect(&f.p("junction/data")).is_err());
    assert_eq!(fs::read(f.p("real/data"))?, b"untouched");
    fs::remove_dir(f.p("junction"))?;
    Ok(())
}

// Standard user-mode boundary: reject changed identity/reparse points at open and publish.
#[test]
fn read_create_and_publish_reject_reparse_and_replaced_identity() -> Result<(), Box<dyn Error>> {
    use hajimi_core::fs_ops::manifest;
    use std::process::Command;
    let f = Fixture::new()?;
    fs::create_dir(f.p("real"))?;
    fs::write(f.p("real/data"), b"untouched")?;
    fs::write(f.p("source"), b"source")?;
    let p = WindowsFs::new();
    let old = p.inspect(&f.p("source"))?;
    fs::rename(f.p("source"), f.p("original"))?;
    fs::write(f.p("source"), b"replacement")?;
    assert!(p.open_read(&f.p("source"), &old).is_err());
    let output = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(f.p("junction"))
        .arg(f.p("real"))
        .output()?;
    assert!(
        output.status.success(),
        "private junction fixture requires no elevation"
    );
    let m = p.inspect(&f.p("real/data"))?;
    assert!(p.open_read(&f.p("junction/data"), &m).is_err());
    assert!(p.create_file(&f.p("junction/new")).is_err());
    let source = manifest(&p, &f.p("source")).map_err(|e| format!("{e:?}"))?;
    assert!(p
        .rename_noreplace(&f.p("source"), &f.p("junction/new"), &source)
        .is_err());
    assert_eq!(fs::read(f.p("real/data"))?, b"untouched");
    assert!(!f.p("real/new").exists());
    assert_eq!(fs::read(f.p("source"))?, b"replacement");
    fs::remove_dir(f.p("junction"))?;
    Ok(())
}

// P0-07b: WindowsFs::path_check delegates to hajimi_core::is_windows_reserved_name.
#[test]
fn reserved_windows_device_names_with_spaces_or_superscripts_are_rejected(
) -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    let p = WindowsFs::new();
    for bad in [
        "CON .txt",
        "NUL .pdf",
        "CONIN$.txt",
        "COM\u{00B9}",
        "LPT0",
        "LPT0.log",
        "aux   .dat",
    ] {
        let candidate = f.p(bad);
        assert!(
            p.inspect(&candidate).is_err(),
            "inspect must reject reserved name {bad:?}"
        );
        assert!(
            p.create_file(&candidate).is_err(),
            "create_file must reject reserved name {bad:?}"
        );
    }
    Ok(())
}

// P1-01: Browser Mark-of-the-Web (:Zone.Identifier:$DATA) is allowed and preserved across Move &
// CopyVerified, while unknown alternate data streams (e.g. :evil:$DATA) remain strictly rejected.
#[test]
fn motw_zone_identifier_allowed_and_preserved_while_unknown_ads_rejected(
) -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    let p = WindowsFs::new();
    let motw_body = b"[ZoneTransfer]\r\nZoneId=3\r\n";

    // 1. AtomicRename (Move/Rename) on a browser-downloaded file with :Zone.Identifier:$DATA succeeds and keeps MOTW.
    let src_move = f.p("download_move.pdf");
    fs::write(&src_move, b"pdf-move-bytes")?;
    fs::write(f.p("download_move.pdf:Zone.Identifier:$DATA"), motw_body)?;
    let dst_move = f.p("moved.pdf");
    move_path(
        &p,
        &src_move,
        &dst_move,
        MoveMode::AtomicRename,
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(&dst_move)?, b"pdf-move-bytes");
    assert_eq!(fs::read(f.p("moved.pdf:Zone.Identifier:$DATA"))?, motw_body);

    // 2. CopyVerified (cross-volume style copy) succeeds AND propagates :Zone.Identifier:$DATA to destination.
    let src_copy = f.p("download_copy.pdf");
    fs::write(&src_copy, b"pdf-copy-bytes")?;
    fs::write(f.p("download_copy.pdf:Zone.Identifier:$DATA"), motw_body)?;
    let dst_copy = f.p("copied.pdf");
    move_path(
        &p,
        &src_copy,
        &dst_copy,
        MoveMode::CopyVerified,
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(&dst_copy)?, b"pdf-copy-bytes");
    assert!(!src_copy.exists());
    assert_eq!(
        fs::read(f.p("copied.pdf:Zone.Identifier:$DATA"))?,
        motw_body,
        "P1-01 regression: MOTW :Zone.Identifier:$DATA must be preserved on CopyVerified"
    );

    // 3. Unknown ADS (:evil:$DATA) is STILL strictly rejected.
    let evil = f.p("evil.txt");
    fs::write(&evil, b"payload")?;
    fs::write(f.p("evil.txt:evil:$DATA"), b"hidden")?;
    assert!(
        p.inspect(&evil).is_err(),
        "unknown ADS :evil:$DATA must remain rejected"
    );
    Ok(())
}
