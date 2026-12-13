use super::*;

#[test]
fn executor_retains_cleanup_failure_paths() -> Result<(), Box<dyn Error>> {
    use hajimi_core::fs_ops::{Checkpoint, FsErrorKind};
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"cleanup")?;
    let p = WindowsFs::new();
    let plan = Planner::build_verified(
        &f.input(vec![ActionSpec::Copy {
            destination: f.text("target"),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: Default::default(),
            on_error: OnError::Stop,
        }])?,
        &p,
    )?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let mut held = None;
    let mut retained = None;
    let mut control = |point, _s: &std::path::Path, t: &std::path::Path| {
        if point == Checkpoint::BeforePublish {
            held = Some(
                OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(t)
                    .map_err(|_| FsErrorKind::Io)?,
            );
            retained = Some(t.to_owned());
            return Err(FsErrorKind::Io);
        }
        Ok(())
    };
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut control,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Failed);
    assert_eq!(r.cleanup_failures.len(), 1);
    assert_eq!(Some(&r.cleanup_failures[0].path), retained.as_ref());
    assert_eq!(fs::read(f.p("source"))?, b"cleanup");
    assert!(!f.p("target").exists());
    drop(held);
    fs::remove_file(retained.ok_or("missing temp")?)?;
    Ok(())
}

struct RejectTrash;
impl hajimi_platform::TrashProvider for RejectTrash {
    fn move_to_trash(&mut self, _: &std::path::Path) -> Result<(), hajimi_platform::PlatformError> {
        Err(hajimi_platform::PlatformError::new(
            hajimi_platform::PlatformOperation::Trash,
            hajimi_platform::PlatformErrorKind::Io,
        ))
    }
}
#[test]
fn trash_failure_restores_default_delete_and_existing_target() -> Result<(), Box<dyn Error>> {
    use hajimi_core::planner::NamespaceEntry;
    for replacement in [false, true] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"source")?;
        fs::write(f.p("target"), b"old")?;
        let p = WindowsFs::with_trash_provider(Box::new(RejectTrash));
        let action = if replacement {
            ActionSpec::Copy {
                destination: f.text("target"),
                conflict_policy: ConflictPolicy::TrashExisting,
                continue_with: Default::default(),
                on_error: OnError::Stop,
            }
        } else {
            ActionSpec::Delete {
                permanent: false,
                on_error: OnError::Stop,
            }
        };
        let mut input = f.input(vec![action])?;
        if replacement {
            input.existing.push(NamespaceEntry {
                path: f.text("target"),
                is_dir: false,
            });
        }
        let plan = Planner::build_verified(&input, &p)?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![0],
            },
            &mut NoCancellation,
        )?;
        assert_eq!(r.results[0].status, ActionStatus::Failed);
        assert!(!r.results[0].committed);
        assert!(r.cleanup_failures.is_empty(), "{:?}", r.cleanup_failures);
        assert_eq!(fs::read(f.p("source"))?, b"source");
        assert_eq!(fs::read(f.p("target"))?, b"old");
        let entries = fs::read_dir(&f.0)?.collect::<Result<Vec<_>, _>>()?;
        assert!(!entries
            .iter()
            .any(|e| e.file_name().to_string_lossy().starts_with(".hajimi")));
    }
    Ok(())
}
#[test]
fn replacement_publish_failure_preserves_source_target_and_reports_cleanup(
) -> Result<(), Box<dyn Error>> {
    use hajimi_core::{
        fs_ops::{Checkpoint, FsErrorKind},
        planner::NamespaceEntry,
    };
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    for policy in [ConflictPolicy::Overwrite, ConflictPolicy::TrashExisting] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"source")?;
        fs::write(f.p("target"), b"old")?;
        let p = WindowsFs::new();
        let mut input = f.input(vec![ActionSpec::Move {
            destination: f.text("target"),
            conflict_policy: policy,
            on_error: OnError::Stop,
        }])?;
        input.existing.push(NamespaceEntry {
            path: f.text("target"),
            is_dir: false,
        });
        let plan = Planner::build_verified(&input, &p)?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let mut lock = None;
        let mut control = |point, _s: &std::path::Path, t: &std::path::Path| {
            if point == Checkpoint::BeforePublish && t.file_name().is_some_and(|n| n == "target") {
                lock = Some(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(1)
                        .open(t)
                        .map_err(|_| FsErrorKind::Io)?,
                );
            }
            Ok::<(), FsErrorKind>(())
        };
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![0],
            },
            &mut control,
        )?;
        assert_eq!(r.results[0].status, ActionStatus::Failed);
        assert!(!r.results[0].committed);
        assert!(r.cleanup_failures.is_empty());
        assert_eq!(fs::read(f.p("source"))?, b"source");
        assert_eq!(fs::read(f.p("target"))?, b"old");
        drop(lock);
    }
    Ok(())
}
#[test]
fn replacement_supports_move_rename_compress_extract_and_directory() -> Result<(), Box<dyn Error>> {
    use hajimi_core::{archive, planner::NamespaceEntry, ArchiveFormat};
    for kind in 0..5 {
        let f = Fixture::new()?;
        let p = WindowsFs::new();
        if kind == 4 {
            fs::create_dir(f.p("source"))?;
            fs::write(f.p("source/data"), b"source")?;
        } else {
            fs::write(f.p("source"), b"source")?;
        }
        if kind == 3 {
            archive::compress(
                &p,
                &f.p("source"),
                &f.p("zip"),
                ArchiveFormat::Zip,
                &mut NoCancellation,
            )?;
            fs::remove_file(f.p("source"))?;
            fs::rename(f.p("zip"), f.p("source"))?;
        }
        fs::write(f.p("target"), b"old")?;
        let action = match kind {
            0 => ActionSpec::Move {
                destination: f.text("target"),
                conflict_policy: ConflictPolicy::Overwrite,
                on_error: OnError::Stop,
            },
            1 => ActionSpec::Rename {
                template: "target".into(),
                conflict_policy: ConflictPolicy::TrashExisting,
                on_error: OnError::Stop,
            },
            2 => ActionSpec::Compress {
                destination: f.text("target"),
                format: ArchiveFormat::Zip,
                conflict_policy: ConflictPolicy::Overwrite,
                on_error: OnError::Stop,
            },
            3 => ActionSpec::Extract {
                destination: f.text("target"),
                conflict_policy: ConflictPolicy::TrashExisting,
                on_error: OnError::Stop,
            },
            _ => ActionSpec::Copy {
                destination: f.text("target"),
                conflict_policy: ConflictPolicy::Overwrite,
                continue_with: Default::default(),
                on_error: OnError::Stop,
            },
        };
        let mut input = f.input(vec![action])?;
        input.existing.push(NamespaceEntry {
            path: f.text("target"),
            is_dir: false,
        });
        let plan = Planner::build_verified(&input, &p)?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![0],
            },
            &mut NoCancellation,
        )?;
        assert_eq!(
            r.results[0].status,
            ActionStatus::Succeeded,
            "kind {kind}: {:?}",
            r.results[0]
        );
        assert!(r.results[0].committed);
        assert!(r.results[0].verification.is_some());
        match kind {
            0 | 1 => {
                assert_eq!(fs::read(f.p("target"))?, b"source");
                assert!(!f.p("source").exists());
            }
            2 => {
                archive::extract(&p, &f.p("target"), &f.p("check"), &mut NoCancellation)?;
                assert_eq!(fs::read(f.p("check/source"))?, b"source");
            }
            3 => assert_eq!(fs::read(f.p("target/source"))?, b"source"),
            _ => assert_eq!(fs::read(f.p("target/data"))?, b"source"),
        }
    }
    Ok(())
}

#[test]
fn delete_and_replacement_source_removal_faults_keep_source() -> Result<(), Box<dyn Error>> {
    use hajimi_core::{
        fs_ops::{Checkpoint, FsErrorKind},
        planner::NamespaceEntry,
    };
    for permanent in [false, true] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"source")?;
        let p = WindowsFs::new();
        let plan = Planner::build_verified(
            &f.input(vec![ActionSpec::Delete {
                permanent,
                on_error: OnError::Stop,
            }])?,
            &p,
        )?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![0],
            },
            &mut |point, _: &std::path::Path, _: &std::path::Path| {
                if point == Checkpoint::BeforeSourceRemove {
                    Err(FsErrorKind::Io)
                } else {
                    Ok(())
                }
            },
        )?;
        assert_eq!(r.results[0].status, ActionStatus::Failed);
        assert!(!r.results[0].committed);
        assert_eq!(fs::read(f.p("source"))?, b"source");
    }
    for fault in [
        Checkpoint::BeforeSourceRemove,
        Checkpoint::BeforeEntryRemove,
    ] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"source")?;
        fs::write(f.p("target"), b"old")?;
        let p = WindowsFs::new();
        let mut input = f.input(vec![ActionSpec::Move {
            destination: f.text("target"),
            conflict_policy: ConflictPolicy::Overwrite,
            on_error: OnError::Stop,
        }])?;
        input.existing.push(NamespaceEntry {
            path: f.text("target"),
            is_dir: false,
        });
        let plan = Planner::build_verified(&input, &p)?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![0],
            },
            &mut |point, _: &std::path::Path, _: &std::path::Path| {
                if point == fault {
                    Err(FsErrorKind::Io)
                } else {
                    Ok(())
                }
            },
        )?;
        assert_eq!(r.results[0].status, ActionStatus::Failed);
        assert!(r.results[0].committed);
        assert!(r.results[0].verification.is_some());
        assert_eq!(fs::read(f.p("source"))?, b"source");
        assert_eq!(fs::read(f.p("target"))?, b"source");
    }
    Ok(())
}
struct FailTrashWithForeignTarget(PathBuf);
impl hajimi_platform::TrashProvider for FailTrashWithForeignTarget {
    fn move_to_trash(&mut self, _: &std::path::Path) -> Result<(), hajimi_platform::PlatformError> {
        assert!(
            fs::write(&self.0, b"foreign mutation").is_ok(),
            "fixture target mutation failed"
        );
        Err(hajimi_platform::PlatformError::new(
            hajimi_platform::PlatformOperation::Trash,
            hajimi_platform::PlatformErrorKind::Io,
        ))
    }
}
#[test]
fn replacement_rollback_refuses_foreign_target_and_reports_original_backup(
) -> Result<(), Box<dyn Error>> {
    use hajimi_core::planner::NamespaceEntry;
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"source")?;
    fs::write(f.p("target"), b"old")?;
    let p = WindowsFs::with_trash_provider(Box::new(FailTrashWithForeignTarget(f.p("target"))));
    let mut input = f.input(vec![ActionSpec::Copy {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::TrashExisting,
        continue_with: Default::default(),
        on_error: OnError::Stop,
    }])?;
    input.existing.push(NamespaceEntry {
        path: f.text("target"),
        is_dir: false,
    });
    let plan = Planner::build_verified(&input, &p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Failed);
    assert!(r.results[0].committed);
    assert_eq!(r.cleanup_failures.len(), 1);
    assert_eq!(fs::read(&r.cleanup_failures[0].path)?, b"old");
    assert_eq!(fs::read(f.p("source"))?, b"source");
    assert_eq!(fs::read(f.p("target"))?, b"foreign mutation");
    fs::remove_file(&r.cleanup_failures[0].path)?;
    Ok(())
}

#[test]
fn replacement_rechecks_frozen_target_inside_publish_transaction() -> Result<(), Box<dyn Error>> {
    use hajimi_core::{
        fs_ops::{Checkpoint, FsErrorKind},
        planner::NamespaceEntry,
    };
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"source")?;
    fs::write(f.p("target"), b"old")?;
    let p = WindowsFs::new();
    let mut input = f.input(vec![ActionSpec::Copy {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::Overwrite,
        continue_with: Default::default(),
        on_error: OnError::Stop,
    }])?;
    input.existing.push(NamespaceEntry {
        path: f.text("target"),
        is_dir: false,
    });
    let plan = Planner::build_verified(&input, &p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut |point, _: &std::path::Path, t: &std::path::Path| {
            if point == Checkpoint::BeforePublish && t.file_name().is_some_and(|n| n == "target") {
                fs::write(t, b"foreign").map_err(|_| FsErrorKind::Io)?;
            }
            Ok(())
        },
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Conflict);
    assert!(!r.results[0].committed);
    assert_eq!(fs::read(f.p("target"))?, b"foreign");
    assert_eq!(fs::read(f.p("source"))?, b"source");
    Ok(())
}

#[test]
fn replacement_failed_cleanup_reports_owned_stage_without_touching_originals(
) -> Result<(), Box<dyn Error>> {
    use hajimi_core::{
        fs_ops::{Checkpoint, FsErrorKind},
        planner::NamespaceEntry,
    };
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"source")?;
    fs::write(f.p("target"), b"old")?;
    let p = WindowsFs::new();
    let mut input = f.input(vec![ActionSpec::Copy {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::Overwrite,
        continue_with: Default::default(),
        on_error: OnError::Stop,
    }])?;
    input.existing.push(NamespaceEntry {
        path: f.text("target"),
        is_dir: false,
    });
    let plan = Planner::build_verified(&input, &p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let mut held = None;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut |point, _: &std::path::Path, t: &std::path::Path| {
            if point == Checkpoint::BeforePublish && t.file_name().is_some_and(|n| n == "target") {
                let stage = fs::read_dir(&f.0)
                    .map_err(|_| FsErrorKind::Io)?
                    .filter_map(Result::ok)
                    .find(|e| e.file_name().to_string_lossy().starts_with(".hajimi-"))
                    .ok_or(FsErrorKind::Io)?
                    .path();
                held = Some(
                    OpenOptions::new()
                        .read(true)
                        .share_mode(1)
                        .open(stage)
                        .map_err(|_| FsErrorKind::Io)?,
                );
                return Err(FsErrorKind::Cancelled);
            }
            Ok(())
        },
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Cancelled);
    assert!(!r.results[0].committed);
    assert_eq!(r.cleanup_failures.len(), 1);
    assert_eq!(fs::read(&r.cleanup_failures[0].path)?, b"source");
    assert_eq!(fs::read(f.p("source"))?, b"source");
    assert_eq!(fs::read(f.p("target"))?, b"old");
    drop(held);
    fs::remove_file(&r.cleanup_failures[0].path)?;
    Ok(())
}

#[test]
fn default_delete_recycles_complete_directory_not_a_local_quarantine() -> Result<(), Box<dyn Error>>
{
    let f = Fixture::new()?;
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/data"), b"recycle directory")?;
    let p = WindowsFs::new();
    let plan = Planner::build_verified(
        &f.input(vec![ActionSpec::Delete {
            permanent: false,
            on_error: OnError::Stop,
        }])?,
        &p,
    )?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Succeeded);
    assert!(r.results[0].committed);
    assert!(!f.p("source").exists());
    let entries = fs::read_dir(&f.0)?.collect::<Result<Vec<_>, _>>()?;
    assert!(!entries
        .iter()
        .any(|e| e.file_name().to_string_lossy().starts_with(".hajimi")));
    let history = l.history(&HistoryQuery {
        run_id: Some(r.run_id),
        ..Default::default()
    })?;
    assert!(history
        .iter()
        .any(|e| e.data.status == ActionStatus::Succeeded && e.data.committed));
    Ok(())
}
