use super::*;
use crate::paths::Mode;
use hajimi_core::ledger::Ledger;
use hajimi_ipc::{Outcome, WirePath};
use serde_json::json;
use std::{
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Fixture(PathBuf, DataPaths);
impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::current_exe()?.with_file_name(format!(
            "s403-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("data"))?;
        fs::create_dir(root.join("inbox"))?;
        let paths = DataPaths::new(Mode::Portable, root.join("data"))?;
        let case = Self(root, paths);
        case.profile(json!({"type":"rename","template":"sorted.txt"}))?;
        Ok(case)
    }
    fn profile(&self, action: serde_json::Value) -> Result {
        fs::write(&self.1.profile,json!({"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"r1","name":"Sort","actions":[action]}]}).to_string())?;
        Ok(())
    }
    fn request(&self, paths: &[&Path]) -> Request {
        Request::RunPaths {
            config: WirePath::from_path(&self.1.profile),
            profile_id: "docs".into(),
            paths: paths.iter().map(|p| WirePath::from_path(p)).collect(),
        }
    }
    fn watch(&self) -> Result {
        fs::write(self.1.root.join("watches.json"),json!({"schema_version":1,"folders":[{"id":"watch","mode":"review","profile_id":"docs","path":self.0.join("inbox")}]}).to_string())?;
        Ok(())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn trust_is_bound_to_local_path_id_and_snapshot() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    assert_eq!(
        host.request(Request::Ping {}, &mut notes),
        Response::Pong {}
    );
    let input = f.0.join("test.txt");
    fs::write(&input, "keep")?;
    let other = f.0.join("untrusted.json");
    fs::copy(&f.1.profile, &other)?;
    for (path, id) in [(&other, "docs"), (&f.1.profile, "other")] {
        let r = Request::RunPaths {
            config: WirePath::from_path(path),
            profile_id: id.into(),
            paths: vec![WirePath::from_path(&input)],
        };
        assert_eq!(
            host.request(r, &mut notes),
            Response::Rejected {
                reason: Rejection::ProfileMismatch
            }
        );
    }
    f.profile(json!({"type":"rename","template":"new.txt"}))?;
    assert!(matches!(
        host.request(f.request(&[&input]), &mut notes),
        Response::Rejected { .. }
    ));
    assert!(input.exists());
    assert_eq!(
        host.request(Request::ReloadConfig {}, &mut notes),
        Response::Reloaded {}
    );
    assert!(matches!(
        host.request(f.request(&[&input]), &mut notes),
        Response::RunPaths { .. }
    ));
    assert_eq!(fs::read(f.0.join("new.txt"))?, b"keep");
    Ok(())
}
#[test]
fn mixed_inputs_preserve_order_and_durable_conflicts() -> Result {
    let f = Fixture::new()?;
    let bad = f.0.join("a.pdf.exe");
    let good = f.0.join("z.txt");
    let conflict = f.0.join("b.txt");
    for p in [&bad, &good, &conflict] {
        fs::write(p, "test")?;
    }
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let r = host.request(
        f.request(&[
            &good,
            &bad,
            &f.0.join("missing"),
            &conflict,
            &f.1.profile,
            &f.1.history,
            &f.0,
        ]),
        &mut notes,
    );
    assert_eq!(
        r,
        Response::RunPaths {
            outcomes: vec![
                Outcome::Applied { run_id: 1 },
                Outcome::NeedsReview,
                Outcome::Failed,
                Outcome::NeedsReview,
                Outcome::Failed,
                Outcome::Failed,
                Outcome::Failed
            ]
        }
    );
    assert_eq!(notes.reviews, 2);
    assert_eq!(
        host.request(Request::GetStatus {}, &mut notes),
        Response::Status { pending_review: 2 }
    );
    drop(host);
    let ledger = Ledger::open(&f.1.history)?;
    assert_eq!(ledger.pending_review_count()?, 2);
    assert!(bad.exists() && conflict.exists() && !good.exists());
    Ok(())
}

#[test]
fn s5_r4_online_collision_keeps_first_input_and_one_batch() -> Result {
    let f = Fixture::new()?;
    let first = f.0.join("z.txt");
    let conflict = f.0.join("a.txt");
    let other = f.0.join("inbox/y.txt");
    for p in [&first, &conflict, &other] {
        fs::write(p, p.to_string_lossy().as_bytes())?;
    }
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    assert_eq!(
        host.request(f.request(&[&first, &conflict, &other]), &mut notes),
        Response::RunPaths {
            outcomes: vec![
                Outcome::Applied { run_id: 1 },
                Outcome::NeedsReview,
                Outcome::Applied { run_id: 1 }
            ]
        }
    );
    assert_eq!(
        fs::read_to_string(f.0.join("sorted.txt"))?,
        first.to_string_lossy()
    );
    assert!(conflict.exists());
    assert_eq!(notes.reviews, 1);
    Ok(())
}

#[test]
fn s5_r4_uncertain_intent_skips_unattempted_chains() -> Result {
    let f = Fixture::new()?;
    f.profile(json!({"type":"rename","template":"out-{filename}"}))?;
    let first = f.0.join("z.txt");
    let second = f.0.join("a.txt");
    for p in [&first, &second] {
        fs::write(p, b"keep")?;
    }
    let mut host = Host::open(f.1.clone())?;
    let db = rusqlite::Connection::open(&f.1.history)?;
    db.execute_batch("CREATE TRIGGER stop_intent BEFORE INSERT ON action_records BEGIN SELECT RAISE(ABORT,'test'); END;")?;
    assert_eq!(
        host.request(f.request(&[&first, &second]), &mut Notices::default()),
        Response::RunPaths {
            outcomes: vec![Outcome::Uncertain, Outcome::Skipped]
        }
    );
    assert!(first.exists() && second.exists());
    Ok(())
}

#[test]
fn s5_r4_desktop_drop_and_online_run_paths_execute_one_three_file_aggregate() -> Result {
    for online in [false, true] {
        let f = Fixture::new()?;
        let target = f.0.join(if online {
            "online-list.txt"
        } else {
            "drop-list.txt"
        });
        f.profile(json!({
            "type": "create_list", "destination": target, "format": "txt",
            "conflict_policy": "rename_new", "on_error": "stop"
        }))?;
        let mut host = Host::open(f.1.clone())?;
        let inputs = ["one.txt", "two.txt", "three.txt"].map(|name| f.0.join(name));
        for path in &inputs {
            fs::write(path, b"batch input")?;
        }
        let mut notes = Notices::default();
        if online {
            let paths = inputs
                .iter()
                .map(|path| WirePath::from_path(path))
                .collect();
            let response = host.request(
                Request::RunPaths {
                    config: WirePath::from_path(&f.1.profile),
                    profile_id: "docs".into(),
                    paths,
                },
                &mut notes,
            );
            let Response::RunPaths { outcomes } = response else {
                return Err("online batch rejected".into());
            };
            assert_eq!(outcomes.len(), 3);
            assert!(outcomes
                .iter()
                .all(|outcome| matches!(outcome, Outcome::Applied { .. })));
        } else {
            assert!(host
                .drop_paths(inputs.to_vec(), false, &mut notes)
                .is_none());
        }
        assert_eq!(notes.reviews, 0);
        assert_eq!(notes.failures, 0);
        assert_eq!(host.ledger.pending_review_count()?, 0);
        assert_eq!(
            fs::read_dir(&f.0)?
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains("-list"))
                .count(),
            1
        );
        let content = fs::read_to_string(target)?;
        assert_eq!(content.lines().count(), 3);
        for path in &inputs {
            assert!(content.contains(&path.to_string_lossy().replace('\\', "/")));
        }
    }
    Ok(())
}

#[test]
fn floating_rejects_the_whole_batch_without_replacing_unpaired_utf16() -> Result {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let f = Fixture::new()?;
    f.profile(json!({"type":"rename","template":"sorted-{name}"}))?;
    let ordinary = f.0.join("ordinary.txt");
    let mut name = OsString::from_wide(&[0xd800]);
    name.push(".txt");
    let unpaired = f.0.join(name);
    let replacement = f.0.join("\u{fffd}.txt");
    assert!(unpaired.to_str().is_none());
    fs::write(&ordinary, "ordinary")?;
    fs::write(&unpaired, "raw")?;
    fs::write(&replacement, "different")?;
    let mut host = Host::open(f.1.clone())?;
    for always_preview in [false, true] {
        let mut notes = Notices::default();
        let paths = vec![ordinary.clone(), unpaired.clone()];
        assert!(host.drop_paths(paths, always_preview, &mut notes).is_none());
        assert_eq!((notes.failures, notes.reviews), (2, 0));
        let detail = notes.detail.ok_or("missing drop failure reason")?;
        assert_eq!(detail, "drop.path_unrepresentable");
        assert!(crate::i18n::ZH.text(detail).contains("未更改任何项目"));
        assert!(host.pending_previews().is_empty());
        assert_eq!(host.ledger.pending_review_count()?, 0);
        assert_eq!(fs::read(&ordinary)?, b"ordinary");
        assert_eq!(fs::read(&unpaired)?, b"raw");
        assert_eq!(fs::read(&replacement)?, b"different");
        assert!(!f.0.join("sorted-ordinary").try_exists()?);
        assert!(!f.0.join("sorted-\u{fffd}").try_exists()?);
    }
    let db = rusqlite::Connection::open(&f.1.history)?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |row| row.get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn basket_cross_directory_preview_can_retry_and_cancel_without_running() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let a = f.0.join("a.txt");
    let b = f.0.join("inbox/a.txt");
    fs::write(&a, "one")?;
    fs::write(&b, "two")?;
    host.set_basket_collecting(true);
    host.add_basket_paths(vec![a.clone(), f.1.profile.clone(), f.0.clone()]);
    let batch = host.add_basket_paths(vec![a.clone(), b.clone()]);
    assert_eq!(batch.items.len(), 2);
    assert!(host.pending_previews().is_empty());
    let mut notes = Notices::default();
    fs::remove_file(&b)?;
    assert!(host.flush_basket_to_preview(&mut notes).is_err());
    assert_eq!(host.basket_snapshot(), batch);
    assert!(host.pending_previews().is_empty());
    fs::write(&b, "two")?;
    let preview = host
        .flush_basket_to_preview(&mut Notices::default())
        .map_err(|e| e.key)?;
    assert!(host.is_basket_collecting());
    assert!(host.basket_snapshot().items.is_empty());
    assert_eq!(host.pending_previews().len(), 1);
    assert_eq!(preview.chains.len(), 2);
    host.reject_pending_drop(&preview.id)?;
    assert!(host.pending_previews().is_empty());
    assert!(host.recent_drop_results().is_empty());
    assert_eq!(fs::read(a)?, b"one");
    assert_eq!(fs::read(b)?, b"two");
    Ok(())
}

#[test]
fn basket_accepts_a_directory_with_a_trailing_separator_first() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let dir = f.0.join("inbox");
    let snap = host.add_basket_paths(vec![dir.join(""), dir.clone()]);
    let report = snap.last_add.ok_or("missing add report")?;
    assert_eq!((report.added, report.duplicates, report.skipped), (1, 1, 0));
    assert!(snap.items[0].is_dir);
    assert_eq!(snap.items[0].path, dir.to_string_lossy());
    Ok(())
}

#[test]
fn basket_reports_skipped_and_duplicate_drops_to_later_readers() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let a = f.0.join("a.txt");
    fs::write(&a, "one")?;
    host.add_basket_paths(vec![a.clone(), a, f.1.profile.clone(), f.0.join("missing")]);
    let snap = serde_json::to_value(host.basket_snapshot())?;
    assert_eq!(snap["last_add"]["added"], 1);
    assert_eq!(snap["last_add"]["duplicates"], 1);
    assert_eq!(snap["last_add"]["skipped"], 2);
    assert!(serde_json::to_value(host.clear_basket())?["last_add"].is_null());
    Ok(())
}

#[test]
fn floating_always_preview_keeps_the_frozen_plan_and_does_not_mutate_sources() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let Some(preview) = host.drop_paths(vec![source.clone()], true, &mut notes) else {
        return Err(invalid().into());
    };
    assert_eq!(notes.reviews, 1);
    assert_eq!(fs::read(&source)?, b"keep");
    assert!(preview.chains[0].steps[0]
        .to
        .as_deref()
        .is_some_and(|p| p.ends_with("/sorted.txt")));
    assert!(host.pending_drop.contains_key(&preview.id));
    assert!(!f.0.join("sorted.txt").exists());
    Ok(())
}

#[test]
fn floating_approval_executes_once_and_returns_each_step_result() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("missing preview")?;
    let result = host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes)?;
    assert_eq!(result.chains[0].status, "succeeded");
    assert_eq!(result.chains[0].steps[0].status, "succeeded");
    assert!(!source.exists());
    assert!(f.0.join("sorted.txt").exists());
    assert!(host.pending_previews().is_empty());
    assert!(matches!(
        host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes),
        Err("drop.preview_unavailable")
    ));
    Ok(())
}

#[test]
fn floating_high_risk_requires_an_explicit_second_approval() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.pdf.exe");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![source.clone()], false, &mut notes)
        .ok_or("risk preview missing")?;
    assert!(preview.chains[0].requires_high_risk_approval);
    assert!(!preview.chains[0].selected_by_default);
    assert!(matches!(
        host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes),
        Err("drop.approval_required")
    ));
    assert!(source.exists());
    let result = host.approve_pending_drop(&preview.id, vec![0], vec![0], &mut notes)?;
    assert_eq!(result.chains[0].status, "succeeded");
    assert!(!source.exists());
    Ok(())
}

#[test]
fn preview_refresh_uses_original_order_and_never_applies_the_new_plan() -> Result {
    let f = Fixture::new()?;
    f.profile(json!({"type":"rename","template":"{counter}.txt"}))?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let a = f.0.join("a.txt");
    let z = f.0.join("z.txt");
    fs::write(&a, "old")?;
    fs::write(&z, "keep")?;
    let old = host
        .drop_paths(vec![z.clone(), a.clone()], true, &mut notes)
        .ok_or("preview")?;
    let dto = serde_json::to_value(&old)?;
    assert_eq!(
        dto["chains"][0]["matches"][0],
        json!({"rule_id":"r1","name":"Sort","reason":{"key":"evaluator.all_matched","params":{"condition_count":0}}})
    );
    assert_eq!(dto["chains"][0]["steps"][0]["action"], "action.rename");
    fs::write(&a, "changed")?;
    let new = host.refresh_pending_drop(&old.id)?;
    assert_ne!(old.id, new.id);
    assert_eq!(host.pending_previews().len(), 1);
    assert!(new.chains[0].steps[0]
        .to
        .as_deref()
        .is_some_and(|p| p.ends_with("/2.txt")));
    assert!(matches!(
        host.approve_pending_drop(&old.id, vec![0], vec![], &mut notes),
        Err("drop.preview_unavailable")
    ));
    assert_eq!(fs::read(&a)?, b"changed");
    for (ids, approvals) in [
        (vec![], vec![]),
        (vec![0, 0], vec![]),
        (vec![2], vec![]),
        (vec![1], vec![0]),
    ] {
        assert!(matches!(
            host.approve_pending_drop(&new.id, ids, approvals, &mut notes),
            Err("drop.selection_required")
        ));
    }
    let result = host.approve_pending_drop(&new.id, vec![0], vec![], &mut notes)?;
    assert_eq!(result.chains[0].steps[0].status, "succeeded");
    assert_eq!(result.chains[1].steps[0].status, "skipped");
    assert_eq!(fs::read(f.0.join("2.txt"))?, b"changed");
    assert_eq!(fs::read(&z)?, b"keep");
    Ok(())
}

#[test]
fn preview_reject_and_failed_refresh_retire_the_id() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let old = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    host.reject_pending_drop(&old.id)?;
    assert!(matches!(
        host.refresh_pending_drop(&old.id),
        Err("drop.preview_unavailable")
    ));
    assert_eq!(fs::read(&source)?, b"keep");
    let old = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    fs::rename(&source, f.0.join("elsewhere"))?;
    assert!(matches!(
        host.refresh_pending_drop(&old.id),
        Err("drop.planning_failed")
    ));
    assert!(matches!(
        host.approve_pending_drop(&old.id, vec![0], vec![], &mut notes),
        Err("drop.preview_unavailable")
    ));
    assert!(host.pending_previews().is_empty());
    Ok(())
}

#[test]
fn preview_same_id_profile_reload_cannot_authorize_a_frozen_plan() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let old = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    f.profile(json!({"type":"rename","template":"other.txt"}))?;
    assert_eq!(
        host.request(Request::ReloadConfig {}, &mut notes),
        Response::Reloaded {}
    );
    assert!(matches!(
        host.refresh_pending_drop(&old.id),
        Err("drop.profile_changed")
    ));
    assert!(matches!(
        host.approve_pending_drop(&old.id, vec![0], vec![], &mut notes),
        Err("drop.preview_unavailable")
    ));
    assert_eq!(fs::read(source)?, b"keep");
    assert!(host.pending_previews().is_empty());
    Ok(())
}

#[test]
fn preview_refuses_changed_source_and_new_target_without_replanning() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    let target = f.0.join("sorted.txt");
    fs::write(&source, "initial")?;
    let mut notes = Notices::default();
    for status in ["stale", "conflict"] {
        let plan = host
            .drop_paths(vec![source.clone()], true, &mut notes)
            .ok_or("preview")?;
        fs::write(
            if status == "stale" { &source } else { &target },
            "changed contents",
        )?;
        let report = host.approve_pending_drop(&plan.id, vec![0], vec![], &mut notes)?;
        assert_eq!(report.chains[0].steps[0].status, status);
        assert_eq!(fs::read(&source)?, b"changed contents");
        assert!(host.pending_previews().is_empty());
    }
    assert_eq!(fs::read(target)?, b"changed contents");
    assert!(!f.0.join("sorted (1).txt").exists());
    Ok(())
}

#[test]
fn preview_uncertain_run_preserves_step_evidence_and_cannot_be_replayed() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "once")?;
    let mut notes = Notices::default();
    let old = host
        .drop_paths(vec![source], true, &mut notes)
        .ok_or("preview")?;
    let db = rusqlite::Connection::open(&f.1.history)?;
    db.execute_batch(
        "CREATE TRIGGER stop_summary BEFORE UPDATE ON runs BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    let report = host.approve_pending_drop(&old.id, vec![0], vec![], &mut notes)?;
    assert!(report.uncertain);
    assert_eq!(report.chains[0].steps[0].status, "succeeded");
    assert!(matches!(
        host.approve_pending_drop(&old.id, vec![0], vec![], &mut notes),
        Err("drop.preview_unavailable")
    ));
    assert!(matches!(
        host.refresh_pending_drop(&old.id),
        Err("drop.preview_unavailable")
    ));
    assert_eq!(fs::read(f.0.join("sorted.txt"))?, b"once");
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |row| row.get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[test]
fn preview_execution_error_is_cached_as_uncertain_and_cannot_be_replayed() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    let db = rusqlite::Connection::open(&f.1.history)?;
    db.execute_batch(
        "CREATE TRIGGER stop_start BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    let result = host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes)?;
    assert_eq!(result.run_id, None);
    assert!(result.uncertain);
    assert_eq!(result.chains[0].steps[0].status, "uncertain");
    let cached = host
        .drop_execution_result(&preview.id)
        .ok_or("missing cached result")?;
    assert_eq!(cached.id, preview.id);
    assert!(cached.uncertain);
    assert_eq!(cached.chains[0].steps[0].status, "uncertain");
    assert!(matches!(
        host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes),
        Err("drop.preview_unavailable")
    ));
    assert_eq!(fs::read(source)?, b"keep");
    Ok(())
}

#[test]
fn floating_low_risk_default_path_executes_via_the_shared_scheduler() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("incoming.txt");
    fs::write(&source, "safe")?;
    let mut notes = Notices::default();
    let preview = host.drop_paths(vec![source.clone()], false, &mut notes);
    assert!(preview.is_none());
    assert!(!source.exists());
    assert_eq!(fs::read(f.0.join("sorted.txt"))?, b"safe");
    Ok(())
}
#[test]
fn uncertain_commit_is_not_reported_as_success_or_replayed() -> Result {
    let f = Fixture::new()?;
    let input = f.0.join("input.txt");
    fs::write(&input, "one")?;
    let mut host = Host::open(f.1.clone())?;
    let db = rusqlite::Connection::open(&f.1.history)?;
    db.execute_batch(
        "CREATE TRIGGER stop_summary BEFORE UPDATE ON runs BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    let mut notes = Notices::default();
    assert_eq!(
        host.request(f.request(&[&input]), &mut notes),
        Response::RunPaths {
            outcomes: vec![Outcome::Uncertain]
        }
    );
    assert_eq!(fs::read(f.0.join("sorted.txt"))?, b"one");
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |row| row.get::<_, i64>(0))?,
        1
    );
    Ok(())
}
#[test]
fn watch_pause_lock_resume_and_shared_suppression() -> Result {
    let f = Fixture::new()?;
    f.watch()?;
    let target = f.0.join("inbox/sorted.txt");
    f.profile(
        json!({"type":"move","destination":target.to_str().ok_or("path")?.replace('\\',"/")}),
    )?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let input = f.0.join("input.txt");
    fs::write(&input, "one")?;
    let r = host.request(f.request(&[&input]), &mut notes);
    assert_eq!(
        r,
        Response::RunPaths {
            outcomes: vec![Outcome::Applied { run_id: 1 }]
        }
    );
    host.tick(true, &mut notes);
    let other = f.0.join("inbox/other.txt");
    fs::write(&other, "two")?;
    let poll = |h: &mut Host, n: &mut Notices, paused| {
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(110));
            h.tick(paused, n);
        }
    };
    poll(&mut host, &mut notes, true);
    assert_eq!(notes.reviews, 0);
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&other)?;
    poll(&mut host, &mut notes, false);
    assert_eq!(notes.reviews, 0);
    drop(lock);
    poll(&mut host, &mut notes, false);
    assert_eq!(notes.reviews, 1);
    fs::write(f.0.join("inbox/live.txt"), "three")?;
    poll(&mut host, &mut notes, false);
    assert_eq!(notes.reviews, 2);
    assert_eq!(notes.failures, 0);
    Ok(())
}
#[test]
fn partial_scheduler_failure_keeps_notification_and_each_failure() {
    use hajimi_core::{
        watcher::{ScheduleFailure, SchedulerErrorKind},
        LocalizedMessage,
    };
    let failure = ScheduleFailure {
        path: "file".into(),
        kind: SchedulerErrorKind::Ledger,
        message: LocalizedMessage::new("ledger.operation_failed"),
    };
    let mut notes = Notices::default();
    notes.consume(Err(SchedulerError {
        kind: failure.kind,
        message: failure.message.clone(),
        failures: vec![failure.clone(), failure],
        events: vec![SchedulerEvent::ReviewQueued {
            folder_id: "folder".into(),
            profile_id: "docs".into(),
            path: "other".into(),
            review_id: 1,
            run_id: 1,
            reason: LocalizedMessage::new("watch.review_mode"),
        }],
    }));
    assert_eq!((notes.reviews, notes.failures), (1, 2));
}
#[test]
fn nested_inputs_do_not_execute_twice() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let parent = f.0.join("inbox");
    let child = parent.join("child.txt");
    fs::write(&child, "keep")?;
    assert_eq!(
        host.request(f.request(&[&child, &parent]), &mut Notices::default()),
        Response::RunPaths {
            outcomes: vec![Outcome::Failed, Outcome::Failed]
        }
    );
    assert!(child.exists());
    Ok(())
}
#[test]
fn explicit_directory_publish_suppresses_its_watched_children() -> Result {
    let f = Fixture::new()?;
    f.watch()?;
    let destination = f.0.join("inbox/published");
    let action =
        json!({"type":"move","destination":destination.to_str().ok_or("path")?.replace('\\',"/")});
    let profile = json!({"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"dir","name":"Sort","target_kind":"directory","actions":[action]}]});
    fs::write(&f.1.profile, profile.to_string())?;
    let watch = f.1.root.join("watches.json");
    let mut config: serde_json::Value = serde_json::from_str(&fs::read_to_string(&watch)?)?;
    config["folders"][0]["recursive"] = json!(true);
    fs::write(watch, config.to_string())?;
    let input = f.0.join("dir");
    fs::create_dir(&input)?;
    fs::write(input.join("item.txt"), "contents")?;
    let mut host = Host::open(f.1.clone())?;
    assert_eq!(
        host.request(f.request(&[&input]), &mut Notices::default()),
        Response::RunPaths {
            outcomes: vec![Outcome::Applied { run_id: 1 }]
        }
    );
    assert_eq!(fs::read(destination.join("item.txt"))?, b"contents");
    host.config.engine.rescan(Instant::now());
    assert_eq!(host.config.engine.pending_count(), 0);
    Ok(())
}
#[test]
fn explicit_review_does_not_reenter_the_watcher() -> Result {
    let f = Fixture::new()?;
    f.watch()?;
    let mut host = Host::open(f.1.clone())?;
    let input = f.0.join("inbox/risk.pdf.exe");
    fs::write(&input, "sample")?;
    assert_eq!(
        host.request(f.request(&[&input]), &mut Notices::default()),
        Response::RunPaths {
            outcomes: vec![Outcome::NeedsReview]
        }
    );
    host.config.engine.push_event(input, Instant::now());
    assert_eq!(host.config.engine.pending_count(), 0);
    Ok(())
}

#[test]
fn profiles_restart_routes_selected_drop_and_keeps_watch_and_pipe_bindings() -> Result {
    let f = Fixture::new()?;
    f.watch()?;
    let original = fs::read(&f.1.profile)?;
    let other = f.1.root.join("profile-1.json");
    fs::write(&other, json!({"schema_version":1,"id":"zzz","name":"Other","rules":[{"id":"r","name":"Other","actions":[{"type":"rename","template":"z-{filename}"}]}]}).to_string())?;
    fs::write(
        f.1.root.join("profiles.json"),
        json!({"schema_version":1,"selected":"zzz","slots":[1]}).to_string(),
    )?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let input = f.0.join("drop.txt");
    fs::write(&input, "drop")?;
    host.drop_paths(vec![input], false, &mut notes);
    assert!(f.0.join("z-drop.txt").is_file());
    let input = f.0.join("pipe.txt");
    fs::write(&input, "other")?;
    for (path, id) in [(&other, "docs"), (&f.1.profile, "zzz"), (&other, "zzz")] {
        let r = host.request(
            Request::RunPaths {
                config: WirePath::from_path(path),
                profile_id: id.into(),
                paths: vec![WirePath::from_path(&input)],
            },
            &mut notes,
        );
        if path == &other && id == "zzz" {
            assert_eq!(
                r,
                Response::RunPaths {
                    outcomes: vec![Outcome::Applied { run_id: 2 }]
                }
            );
        } else {
            assert_eq!(
                r,
                Response::Rejected {
                    reason: Rejection::ProfileMismatch
                }
            );
        }
    }
    assert_eq!(fs::read(f.0.join("z-pipe.txt"))?, b"other");
    fs::write(&input, "base")?;
    assert_eq!(
        host.request(f.request(&[&input]), &mut notes),
        Response::RunPaths {
            outcomes: vec![Outcome::Applied { run_id: 3 }]
        }
    );
    assert_eq!(fs::read(f.0.join("sorted.txt"))?, b"base");
    fs::write(f.0.join("inbox/live.txt"), "watch")?;
    for _ in 0..30 {
        thread::sleep(Duration::from_millis(100));
        host.tick(false, &mut notes);
        if notes.reviews > 0 {
            break;
        }
    }
    assert_eq!((notes.reviews, notes.failures), (1, 0));
    let db = rusqlite::Connection::open(other.with_file_name("history.sqlite"))?;
    assert_eq!(
        db.query_row(
            "SELECT group_concat(profile_id) FROM (SELECT profile_id FROM runs ORDER BY id)",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "zzz,zzz,docs,docs"
    );
    assert_eq!(fs::read(&f.1.profile)?, original);
    Ok(())
}

#[test]
fn profiles_reject_missing_selections_duplicate_ids_and_unlisted_files() -> Result {
    let f = Fixture::new()?;
    let extra = f.1.root.join("profile-1.json");
    fs::copy(&f.1.profile, &extra)?;
    let mut host = Host::open(f.1.clone())?;
    let index = f.1.root.join("profiles.json");
    for (selected, slots) in [("docs", vec![1]), ("missing", vec![]), ("docs", vec![2])] {
        fs::write(
            &index,
            json!({"schema_version":1,"selected":selected,"slots":slots}).to_string(),
        )?;
        assert!(matches!(
            host.request(Request::ReloadConfig {}, &mut Notices::default()),
            Response::Rejected { .. }
        ));
    }
    Ok(())
}

#[test]
fn profiles_create_edit_switch_restart_and_retire_approvals() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let source = f.0.join("sample.txt");
    fs::write(&source, "keep")?;
    let mut notes = Notices::default();
    let old = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    let original = host.profile_state()?.json;
    let mut p = json!({"schema_version":1,"id":"zzz","name":"New","rules":[{"id":"r","name":"R","actions":[{"type":"rename","template":"first.txt"}]}]});
    let state = host.save_profile(&p.to_string(), true, original.as_deref())?;
    assert!(host
        .save_profile(&p.to_string(), true, state.json.as_deref())
        .is_err());
    let base = host.select_profile("docs", state.json.as_deref())?;
    assert!(host
        .approve_pending_drop(&old.id, vec![0], vec![], &mut notes)
        .is_err());
    let selected = host.select_profile("zzz", base.json.as_deref())?;
    let old = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    p["rules"][0]["actions"][0]["template"] = json!("edited.txt");
    let updated = host.save_profile(&p.to_string(), false, selected.json.as_deref())?;
    assert!(host.refresh_pending_drop(&old.id).is_err());
    assert_eq!(fs::read(&source)?, b"keep");
    assert!(host
        .save_profile(&p.to_string(), false, selected.json.as_deref())
        .is_err());
    let exported = host.export_profile(updated.json.as_deref())?;
    let again = host.export_profile(updated.json.as_deref())?;
    assert_ne!(exported, again);
    assert_eq!(
        Profile::from_json(&fs::read_to_string(exported)?)?,
        Profile::from_json(&p.to_string())?
    );
    drop(host);
    let mut host = Host::open(f.1.clone())?;
    host.drop_paths(vec![source], false, &mut notes);
    assert_eq!(fs::read(f.0.join("edited.txt"))?, b"keep");
    Ok(())
}

#[test]
fn profiles_first_save_preserves_opaque_data_and_external_edit_wins() -> Result {
    let f = Fixture::new()?;
    fs::remove_file(&f.1.profile)?;
    let mut host = Host::open(f.1.clone())?;
    assert!(host.profile_state()?.json.is_none());
    let p = json!({"schema_version":1,"id":"../nested","name":"P","rules":[{"id":"r","name":"R","enabled":false,"conditions":[{"type":"size","comparison":"less","bytes":u64::MAX}],"actions":[{"type":"future","options":{"n":u64::MAX}}]}]});
    let state = host.save_profile(&p.to_string(), true, None)?;
    assert_eq!(
        Profile::from_json(&fs::read_to_string(&f.1.profile)?)?,
        Profile::from_json(&p.to_string())?
    );
    let mut changed = p.clone();
    changed["rules"][0]["enabled"] = json!(true);
    assert!(host
        .save_profile(&changed.to_string(), false, state.json.as_deref())
        .is_err());
    changed["rules"][0]["enabled"] = json!(false);
    changed["name"] = json!("Hand edited");
    fs::write(&f.1.profile, changed.to_string())?;
    assert!(host
        .save_profile(&p.to_string(), false, state.json.as_deref())
        .is_err());
    assert_eq!(fs::read_to_string(&f.1.profile)?, changed.to_string());
    let remote = host.editor_state()?;
    assert_eq!(
        Profile::from_json(remote.json.as_deref().ok_or("profile")?)?.name,
        "Hand edited"
    );
    let mut fork = p.clone();
    fork["id"] = json!("fork");
    let forked = host.save_profile(&fork.to_string(), true, remote.json.as_deref())?;
    assert_eq!(fs::read_to_string(&f.1.profile)?, changed.to_string());
    assert_eq!(
        Profile::from_json(forked.json.as_deref().ok_or("fork")?)?.id,
        "fork"
    );
    Ok(())
}

#[test]
fn profiles_unindexed_exports_and_replaced_slots_cannot_apply() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let base = host.profile_state()?;
    let mut p = Profile::from_json(base.json.as_deref().ok_or("profile")?)?;
    p.id = "second".into();
    let selected = host.save_profile(&p.to_json()?, true, base.json.as_deref())?;
    let exported = host.export_profile(selected.json.as_deref())?;
    let source = f.0.join("sample.txt");
    fs::write(&source, "untouched")?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![source.clone()], true, &mut notes)
        .ok_or("preview")?;
    let slot = f.1.root.join("profile-1.json");
    p.name = "Replaced".into();
    fs::write(&slot, p.to_json()?)?;
    for path in [exported, slot] {
        assert_eq!(
            host.request(
                Request::RunPaths {
                    config: WirePath::from_path(&path),
                    profile_id: p.id.clone(),
                    paths: vec![WirePath::from_path(&source)]
                },
                &mut notes
            ),
            Response::Rejected {
                reason: Rejection::ProfileMismatch
            }
        );
    }
    assert!(matches!(
        host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes),
        Err("drop.profile_changed")
    ));
    assert_eq!(fs::read(source)?, b"untouched");
    Ok(())
}

#[test]
fn profiles_removed_slot_loses_pipe_trust_before_reload() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let base = host.profile_state()?;
    let mut other = Profile::from_json(base.json.as_deref().ok_or("base")?)?;
    other.id = "other".into();
    host.save_profile(&other.to_json()?, true, base.json.as_deref())?;
    fs::write(
        f.1.root.join("profiles.json"),
        r#"{"schema_version":1,"selected":"docs","slots":[]}"#,
    )?;
    let source = f.0.join("untouched.txt");
    fs::write(&source, "sample")?;
    let request = Request::RunPaths {
        config: WirePath::from_path(&f.1.root.join("profile-1.json")),
        profile_id: other.id,
        paths: vec![WirePath::from_path(&source)],
    };
    assert_eq!(
        host.request(request, &mut notes),
        Response::Rejected {
            reason: Rejection::ProfileMismatch
        }
    );
    assert_eq!(fs::read(&source)?, b"sample");
    assert!(matches!(
        host.request(f.request(&[&source]), &mut notes),
        Response::RunPaths { .. }
    ));
    Ok(())
}

fn scan(host: &mut Host) -> Result {
    let now = Instant::now();
    host.config.engine.rescan(now);
    for seconds in [1, 2, 3] {
        let c = &mut host.config;
        c.scheduler.poll_and_schedule(
            &mut c.engine,
            now + Duration::from_secs(seconds),
            now_ms(),
            ScheduleContext {
                profiles: &c.catalog.profiles,
                platform: &WindowsFs::for_organizing(),
                ledger: &mut host.ledger,
                services: Some(host.services.as_ref()),
                control: &mut NoCancellation,
            },
        )?;
    }
    Ok(())
}
#[test]
fn panels_bind_pause_filter_restart_review_and_restore() -> Result {
    use hajimi_core::MonitorMode::*;
    let f = Fixture::new()?;
    let mut h = Host::open(f.1.clone())?;
    let root = f.0.join("inbox");
    let mut w = WatchFolder {
        id: "w".into(),
        path: root.clone(),
        profile_id: "docs".into(),
        mode: Paused,
        recursive: false,
    };
    h.save_watches(vec![], vec![w.clone()])?;
    assert!(h.save_watches(vec![], vec![]).is_err());
    assert!(h
        .save_watches(vec![w.clone()], vec![w.clone(), w.clone()])
        .is_err());
    let input = root.join("中文 sample.txt");
    fs::write(&input, "keep")?;
    fs::create_dir(root.join("sub"))?;
    fs::write(root.join("sub/deep.txt"), "keep")?;
    fs::write(root.join("a.bak"), "ignored")?;
    scan(&mut h)?;
    assert_eq!(h.ledger.pending_review_count()?, 0);
    assert!(h.save_ignore(&w, None, "[").is_err());
    h.save_ignore(&w, None, "*.bak")?;
    assert!(h.save_ignore(&w, None, "*").is_err());
    assert_eq!(h.read_ignore(&w)?.as_deref(), Some("*.bak"));
    let old = w.clone();
    w.mode = Review;
    h.save_watches(vec![old], vec![w.clone()])?;
    scan(&mut h)?;
    let id = h.ledger.pending_reviews(10, 0)?[0].id;
    assert_eq!(h.ledger.pending_review_count()?, 1);
    let expected = h.profile_state()?.json;
    h.save_profile(
        r#"{"schema_version":1,"id":"zzz","name":"Z","rules":[]}"#,
        true,
        expected.as_deref(),
    )?;
    drop(h);
    let mut h = Host::open(f.1.clone())?;
    scan(&mut h)?;
    assert_eq!(h.ledger.pending_review_count()?, 1);
    let preview = h.inspect_review(id)?;
    assert!(preview.chains[0].steps[0]
        .to
        .as_ref()
        .ok_or("target")?
        .ends_with("sorted.txt"));
    let result = h.approve_review(id, &preview.id, false)?;
    assert_eq!(result.chains[0].status, "succeeded");
    assert!(h.approve_review(id, &preview.id, false).is_err());
    let run = result.run_id.ok_or("run")?;
    drop(h);
    let mut h = Host::open(f.1.clone())?;
    assert_eq!(h.decision(id)?.run_id, Some(run));
    assert!(h.inspect_review(id).is_err());
    let old = w.clone();
    w.mode = Auto;
    h.save_watches(vec![old], vec![w.clone()])?;
    scan(&mut h)?;
    // 修改点(Step 5): 执行历史仍恰好 2 条（无重复执行），同时 a.bak 命中 .dropitignore 被记录到未匹配/忽略分组。
    assert_eq!(
        h.history(operations::Filter {
            status_group: hajimi_core::ledger::HistoryStatusGroup::Executed,
            ..Default::default()
        })?
        .len(),
        2
    );
    let ignored_rows = h.history(operations::Filter {
        status_group: hajimi_core::ledger::HistoryStatusGroup::UnmatchedIgnored,
        ..Default::default()
    })?;
    assert_eq!(ignored_rows.len(), 1);
    assert_eq!(serde_json::to_value(&ignored_rows[0])?["rule"], "_ignored");
    assert_eq!(
        h.undo_history(run, None)?.results[0].status,
        ActionStatus::Succeeded
    );
    scan(&mut h)?;
    assert_eq!(fs::read(&input)?, b"keep");
    fs::write(root.join("other.txt"), "auto")?;
    scan(&mut h)?;
    assert_eq!(fs::read(root.join("sorted.txt"))?, b"auto");
    h.save_watches(vec![w], vec![])?;
    drop(h);
    assert!(Host::open(f.1.clone())?.config.folders.is_empty());
    Ok(())
}
#[test]
fn panels_protect_risk_rule_source_and_durable_uncertainty() -> Result {
    let f = Fixture::new()?;
    let mut h = Host::open(f.1.clone())?;
    let a = f.0.join("a.pdf.exe");
    let b = f.0.join("b.pdf.exe");
    let c = f.0.join("c.pdf.exe");
    for p in [&a, &b, &c] {
        fs::write(p, "test")?;
    }
    h.request(f.request(&[&a, &b, &c]), &mut Notices::default());
    let plan = h.inspect_review(1)?;
    assert!(!plan.chains[0].selected_by_default);
    assert!(h.approve_review(1, &plan.id, false).is_err());
    let db = rusqlite::Connection::open(&f.1.history)?;
    db.execute_batch(
        "CREATE TRIGGER summary BEFORE UPDATE ON runs BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    assert!(h.approve_review(1, &plan.id, true)?.uncertain);
    drop(h);
    let mut h = Host::open(f.1.clone())?;
    assert!(h.decision(1)?.uncertain);
    assert!(h.inspect_review(1).is_err());
    assert_eq!(fs::read(f.0.join("sorted.txt"))?, b"test");
    let time = fs::metadata(&b)?.modified()?;
    fs::write(&b, "edit")?;
    fs::File::options()
        .write(true)
        .open(&b)?
        .set_modified(time)?;
    assert!(h.inspect_review(2).is_err());
    h.reject_review(2)?;
    assert_eq!(fs::read(&b)?, b"edit");
    let old = h.inspect_review(3)?;
    f.profile(json!({"type":"rename","template":"other.txt"}))?;
    assert!(h.approve_review(3, &old.id, true).is_err());
    drop(h);
    let mut h = Host::open(f.1.clone())?;
    assert!(h.inspect_review(3).is_err());
    assert!(c.exists());
    Ok(())
}
#[test]
fn panels_history_filter_reverse_and_occupied_or_edited_refusal() -> Result {
    let f = Fixture::new()?;
    let a = f.0.join("a.txt");
    let b = f.0.join("b.txt");
    let c = f.0.join("sorted.txt");
    let mut doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(&f.1.profile)?)?;
    doc["rules"][0]["actions"] = json!([{"type":"copy","destination":b.to_string_lossy().replace('\\',"/")},{"type":"rename","template":"sorted.txt"}]);
    fs::write(&f.1.profile, doc.to_string())?;
    for refuse in [false, true] {
        let mut h = Host::open(f.1.clone())?;
        fs::write(&a, "original")?;
        let start = now_ms();
        let run = if refuse { 2 } else { 1 };
        assert_eq!(
            h.apply(
                "docs",
                std::slice::from_ref(&a),
                &mut Notices::default(),
                false
            ),
            vec![Outcome::Applied { run_id: run }]
        );
        let mut filter = operations::Filter {
            filename: Some("a.tx".into()),
            rule: Some("r1".into()),
            from: Some(start),
            to: Some(now_ms() + 1),
            run: Some(run),
            offset: 0,
            ..Default::default()
        };
        let records = h.history(filter.clone())?;
        assert_eq!(records.len(), 4);
        filter.to = Some(start);
        assert!(h.history(filter)?.is_empty());
        if refuse {
            fs::write(&a, "occupied")?;
            fs::write(&b, "external")?;
            assert_eq!(
                h.undo_history(run, Some(records[0].id))?.results[0]
                    .message
                    .key,
                "undo.source_occupied"
            );
            assert_eq!(
                h.undo_history(run, Some(records[2].id))?.results[0]
                    .message
                    .key,
                "undo.target_modified"
            );
            assert_eq!(fs::read(&b)?, b"external");
            assert_eq!(fs::read(&a)?, b"occupied");
            assert!(c.exists());
        } else {
            let result = h.undo_history(run, None)?;
            assert_eq!(
                result
                    .results
                    .iter()
                    .map(|r| r.execution_record_id)
                    .collect::<Vec<_>>(),
                vec![records[0].id, records[2].id]
            );
            assert_eq!(fs::read(&a)?, b"original");
            assert!(!b.exists() && !c.exists());
        }
    }
    Ok(())
}

#[test]
fn review_recovery_distinguishes_unclaimed_from_unknown_and_keeps_ids_independent() -> Result {
    let f = Fixture::new()?;
    let a = f.0.join("A.pdf.exe");
    let b = f.0.join("B.pdf.exe");
    let c = f.0.join("C.pdf.exe");
    for p in [&a, &b, &c] {
        fs::write(p, "keep")?;
    }
    let mut host = Host::open(f.1.clone())?;
    host.request(f.request(&[&a, &b, &c]), &mut Notices::default());
    let db = rusqlite::Connection::open(&f.1.history)?;
    let plan = host.inspect_review(1)?;
    db.execute_batch(
        "CREATE TRIGGER fail_summary BEFORE UPDATE ON runs BEGIN SELECT RAISE(ABORT,'test'); END;",
    )?;
    assert!(host.approve_review(1, &plan.id, true)?.uncertain);
    db.execute_batch("DROP TRIGGER fail_summary;")?;
    drop(host);
    let mut host = Host::open(f.1.clone())?;
    assert!(host.decision(1)?.uncertain);
    assert!(!host.decision(2)?.uncertain);
    assert!(host.decision(999).is_err());
    db.execute_batch("ALTER TABLE review_evidence RENAME TO temporarily_unavailable")?;
    assert!(host.decision(1).is_err());
    assert!(host.decision(2).is_err());
    db.execute_batch("ALTER TABLE temporarily_unavailable RENAME TO review_evidence")?;
    let plan = host.inspect_review(2)?;
    db.execute_batch("CREATE TRIGGER deny_claim BEFORE UPDATE ON review_evidence BEGIN SELECT RAISE(ABORT,'test'); END;")?;
    assert!(host.approve_review(2, &plan.id, true)?.uncertain);
    assert!(!host.decision(2)?.uncertain);
    assert!(host.decision(2)?.run_id.is_none());
    db.execute_batch("DROP TRIGGER deny_claim;")?;
    let plan = host.inspect_review(2)?;
    let result = host.approve_review(2, &plan.id, true)?;
    assert_eq!(result.chains[0].status, "succeeded");
    let plan = host.inspect_review(3)?;
    f.profile(json!({"type":"rename","template":"new.txt"}))?;
    assert!(host.approve_review(3, &plan.id, true).is_err());
    drop(host);
    let mut host = Host::open(f.1.clone())?;
    assert!(host.decision(1)?.uncertain);
    assert_eq!(host.decision(2)?.run_id, result.run_id);
    assert!(!host.decision(2)?.uncertain);
    assert!(!host.decision(3)?.uncertain);
    host.reject_review(3)?;
    assert_eq!(fs::read(c)?, b"keep");
    assert_eq!(host.ledger.pending_review_count()?, 0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM runs", [], |row| row.get::<_, i64>(0))?,
        5
    );
    Ok(())
}

#[test]
fn legacy_pending_copy_and_skipped_collision_preserve_receipts() -> Result {
    let f = Fixture::new()?;
    f.watch()?;
    let input = f.0.join("input.txt");
    let output = f.0.join("inbox/copy.txt");
    f.profile(json!({"type":"copy","destination":output.to_string_lossy().replace('\\',"/"),"conflict_policy":"skip"}))?;
    let mut host = Host::open(f.1.clone())?;
    fs::write(&input, "one")?;
    host.apply(
        "docs",
        std::slice::from_ref(&input),
        &mut Notices::default(),
        false,
    );
    assert_eq!(fs::read(&output)?, b"one");
    let pending = host
        .drop_paths(vec![input.clone()], true, &mut Notices::default())
        .ok_or("pending")?;
    let report =
        host.approve_pending_drop(&pending.id, vec![0], vec![0], &mut Notices::default())?;
    assert_eq!(report.chains[0].steps[0].status, "skipped");
    drop(host);
    let mut host = Host::open(f.1.clone())?;
    scan(&mut host)?;
    assert_eq!(host.ledger.pending_review_count()?, 0);
    let path = f.0.join("inbox/legacy.txt");
    fs::write(&path, "one")?;
    scan(&mut host)?;
    assert_eq!(host.ledger.pending_review_count()?, 1);
    drop(host);
    let db = rusqlite::Connection::open(&f.1.history)?;
    db.execute_batch(
        "DROP TABLE review_evidence; DROP TABLE watch_receipts; DROP TABLE watch_intents;",
    )?;
    let mut host = Host::open(f.1.clone())?;
    scan(&mut host)?;
    assert_eq!(host.ledger.pending_review_count()?, 1);
    assert!(host.inspect_review(1).is_err());
    host.reject_review(1)?;
    assert_eq!(fs::read(path)?, b"one");
    Ok(())
}

#[test]
fn partial_copy_pending_never_replays_via_host_or_rescan() -> Result {
    use hajimi_core::fs_ops::Checkpoint;
    let f = Fixture::new()?;
    let root = f.0.join("inbox");
    let input = root.join("original.txt");
    let first = root.join("copy.txt");
    let occupied = f.0.join("conflict.txt");
    let mut doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(&f.1.profile)?)?;
    doc["rules"][0]["actions"] = json!([&first, &occupied]
        .map(|path| json!({"type":"copy","destination":path.to_string_lossy().replace('\\',"/")})));
    fs::write(&f.1.profile, doc.to_string())?;
    fs::write(&input, "before")?;
    let mut host = Host::open(f.1.clone())?;
    let folder = WatchFolder {
        id: "one".into(),
        path: root.clone(),
        profile_id: "docs".into(),
        mode: hajimi_core::MonitorMode::Auto,
        recursive: false,
    };
    host.save_watches(vec![], vec![folder.clone()])?;
    let now = Instant::now();
    let c = &mut host.config;
    for seconds in [1, 2, 3] {
        c.scheduler.poll_and_schedule(
            &mut c.engine,
            now + Duration::from_secs(seconds),
            now_ms(),
            ScheduleContext {
                profiles: &c.catalog.profiles,
                platform: &WindowsFs::new(),
                ledger: &mut host.ledger,
                services: Some(host.services.as_ref()),
                control: &mut |point, _: &Path, _: &Path| {
                    if point == Checkpoint::BeforePublish && !occupied.exists() {
                        fs::write(&occupied, "external")
                            .map_err(|_| hajimi_core::fs_ops::FsErrorKind::Io)?;
                    }
                    Ok(())
                },
            },
        )?;
    }
    drop(host);
    let mut host = Host::open(f.1.clone())?;
    scan(&mut host)?;
    let pending = host.ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    let review = &pending[0];
    assert_eq!(review.data.reason.key, "watch.execution_conflict");
    assert!(host.inspect_review(review.id).is_err());
    assert!(host.approve_review(review.id, "", true).is_err());
    let actions = host.history(operations::Filter {
        run: Some(review.data.run_id),
        ..Default::default()
    })?;
    assert_eq!(actions.len(), 4);
    assert_eq!(json!(actions)[2]["status"], "succeeded");
    assert_eq!(json!(actions)[0]["status"], "conflict");
    assert_eq!(host.history(Default::default())?.len(), 4);
    assert_eq!(fs::read(&input)?, b"before");
    assert_eq!(fs::read(&first)?, b"before");
    assert_eq!(fs::read(&occupied)?, b"external");
    assert_eq!(fs::read_dir(&root)?.count(), 2);
    host.reject_review(review.id)?;
    let mut review_mode = folder.clone();
    review_mode.mode = hajimi_core::MonitorMode::Review;
    host.save_watches(vec![folder], vec![review_mode])?;
    scan(&mut host)?;
    assert_eq!(host.ledger.pending_review_count()?, 0);
    fs::write(input, "after")?;
    scan(&mut host)?;
    drop(host);
    let mut host = Host::open(f.1.clone())?;
    scan(&mut host)?;
    assert_eq!(host.ledger.pending_review_count()?, 1);
    assert_eq!(fs::read_dir(&root)?.count(), 2);
    Ok(())
}

#[test]
fn drop_preview_populates_source_size_and_modified_ms() -> Result {
    let f = Fixture::new()?;
    let input = f.0.join("report.txt");
    fs::write(&input, b"0123456789abcdef")?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![input], true, &mut notes)
        .ok_or("expected preview")?;
    assert_eq!(preview.chains.len(), 1);
    assert_eq!(preview.chains[0].source_size, Some(16));
    assert!(preview.chains[0]
        .source_modified_ms
        .is_some_and(|ms| ms > 0));
    Ok(())
}

#[test]
fn desktop_plan_resolves_multi_round_rename_collision() -> Result {
    let f = Fixture::new()?;
    let dest = f.0.join("dest");
    fs::create_dir(&dest)?;
    fs::write(dest.join("a.txt"), b"existing-0")?;
    fs::write(dest.join("a (1).txt"), b"existing-1")?;
    let dest_str = dest.to_string_lossy().replace('\\', "/");
    f.profile(json!({
        "type": "move",
        "destination": format!("{dest_str}/{{filename}}"),
        "conflict_policy": "rename_new",
        "on_error": "stop"
    }))?;
    let src = f.0.join("a.txt");
    fs::write(&src, b"new-payload")?;

    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![src.clone()], true, &mut notes)
        .ok_or("expected preview for double collision")?;
    assert_eq!(preview.chains.len(), 1);
    let expected_target = dest.join("a (2).txt");
    let planned_target = preview.chains[0].steps[0]
        .to
        .as_deref()
        .map(PathBuf::from)
        .ok_or("expected target path")?;
    assert_eq!(planned_target, expected_target);

    let result = host.approve_pending_drop(&preview.id, vec![0], vec![0], &mut notes)?;
    assert_eq!(result.chains[0].steps[0].status, "succeeded");
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("a.txt"))?, b"existing-0");
    assert_eq!(fs::read(dest.join("a (1).txt"))?, b"existing-1");
    assert_eq!(fs::read(&expected_target)?, b"new-payload");
    Ok(())
}

#[test]
fn missing_watch_folder_degrades_gracefully_at_startup_without_crashing() -> Result {
    let f = Fixture::new()?;
    let valid_dir = f.0.join("inbox");
    let missing_dir = f.0.join("usb-drive");
    fs::create_dir(&missing_dir)?;

    let mut host = Host::open(f.1.clone())?;
    let valid_folder = WatchFolder {
        id: "valid".into(),
        path: valid_dir.clone(),
        profile_id: "docs".into(),
        mode: hajimi_core::MonitorMode::Review,
        recursive: false,
    };
    let missing_folder = WatchFolder {
        id: "usb".into(),
        path: missing_dir.clone(),
        profile_id: "docs".into(),
        mode: hajimi_core::MonitorMode::Auto,
        recursive: false,
    };
    host.save_watches(vec![], vec![valid_folder.clone(), missing_folder.clone()])?;
    drop(host);

    // Simulate unplugging/deleting one watched folder before cold start.
    fs::remove_dir_all(&missing_dir)?;
    let mut reopened = Host::open(f.1.clone())?;

    // Cold start succeeds and keeps both watch records visible so Settings can edit/remove them.
    let state = serde_json::to_value(reopened.watches()?)?;
    let listed = state["folders"].as_array().ok_or("folders array")?;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["id"], "valid");
    assert_eq!(listed[1]["id"], "usb");

    // Remaining valid watch folder continues scanning and queuing reviews normally.
    fs::write(valid_dir.join("note.txt"), b"hello")?;
    scan(&mut reopened)?;
    assert_eq!(reopened.ledger.pending_review_count()?, 1);

    // Removing the offline folder via Settings succeeds cleanly.
    reopened.save_watches(
        vec![valid_folder.clone(), missing_folder],
        vec![valid_folder],
    )?;
    let cleaned = serde_json::to_value(reopened.watches()?)?;
    assert_eq!(cleaned["folders"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[test]
fn dismiss_execution_result_removes_entry_and_is_idempotent() -> Result {
    let f = Fixture::new()?;
    let src = f.0.join("file.txt");
    fs::write(&src, b"data")?;
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![src], true, &mut notes)
        .ok_or("expected preview")?;
    let result = host.approve_pending_drop(&preview.id, vec![0], vec![0], &mut notes)?;
    assert_eq!(host.recent_drop_results().len(), 1);
    assert!(host.drop_execution_result(&result.id).is_some());

    host.dismiss_execution_result(&result.id);
    assert!(host.recent_drop_results().is_empty());
    assert!(host.drop_execution_result(&result.id).is_none());

    // Idempotent on already-dismissed or unknown IDs.
    host.dismiss_execution_result(&result.id);
    host.dismiss_execution_result("nonexistent-id");
    assert!(host.recent_drop_results().is_empty());
    Ok(())
}

#[test]
fn m2_preview_plan_output_high_risk_execution_and_undo_state() -> Result {
    use crate::commands::operations::UndoState;
    use hajimi_core::planner::PlanOutput;

    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let base = host.profile_state()?;
    let out_dir = f.0.join("m2-out");
    fs::create_dir_all(out_dir.join("parts"))?;
    let list_dest = out_dir
        .join("files.txt")
        .to_string_lossy()
        .replace('\\', "/");
    let parts_dir = out_dir.join("parts").to_string_lossy().replace('\\', "/");

    // 1. M2 high-risk actions (Print / OpenWith / Split with delete_source) force preview + approval.
    let risky_profile = json!({
        "schema_version": 1,
        "id": "m2-risky",
        "name": "M2 Risky",
        "rules": [
            {
                "id": "r-print",
                "name": "Print PDF",
                "enabled": true,
                "conditions": [{"type": "name_glob", "pattern": "*.pdf", "case_sensitive": false}],
                "actions": [{"type": "print", "on_error": "stop"}]
            },
            {
                "id": "r-split",
                "name": "Split Big",
                "enabled": true,
                "conditions": [{"type": "name_glob", "pattern": "*.bin", "case_sensitive": false}],
                "actions": [{
                    "type": "split",
                    "destination_dir": parts_dir,
                    "chunk_bytes": 65536,
                    "delete_source": true,
                    "conflict_policy": "skip",
                    "on_error": "stop"
                }]
            }
        ]
    });
    let saved = host.save_profile(&risky_profile.to_string(), true, base.json.as_deref())?;
    let pdf = f.0.join("doc.pdf");
    let bin = f.0.join("data.bin");
    fs::write(&pdf, b"%PDF-1.4\n")?;
    fs::write(&bin, vec![b'A'; 131_072])?;

    let mut notes = Notices::default();
    let preview = host
        .drop_paths(vec![pdf, bin.clone()], false, &mut notes)
        .ok_or("high-risk M2 actions must always require preview")?;
    assert_eq!(preview.chains.len(), 2);
    let pdf_chain = preview
        .chains
        .iter()
        .find(|c| c.source.ends_with("doc.pdf"))
        .ok_or("pdf chain")?;
    let bin_chain = preview
        .chains
        .iter()
        .find(|c| c.source.ends_with("data.bin"))
        .ok_or("bin chain")?;
    // Print: SideEffectOnly + high-risk
    assert!(pdf_chain.requires_high_risk_approval);
    assert!(!pdf_chain.selected_by_default);
    assert_eq!(pdf_chain.steps[0].output, PlanOutput::SideEffectOnly);
    // Split (delete_source: true): LocalMulti + high-risk
    assert!(bin_chain.requires_high_risk_approval);
    assert!(!bin_chain.selected_by_default);
    assert!(matches!(
        bin_chain.steps[0].output,
        PlanOutput::LocalMulti(ref paths) if paths.len() >= 3
    ));
    // Refuses execution without explicit high-risk approval.
    assert_eq!(
        host.approve_pending_drop(
            &preview.id,
            vec![bin_chain.chain_index as usize],
            vec![],
            &mut notes
        )
        .err(),
        Some("drop.approval_required")
    );
    host.reject_pending_drop(&preview.id)?;

    // 2. Execute CreateList + ChangeProperties via Host -> WindowsFs + WindowsPlatform M2Services,
    //    then verify Row.undo_state == UndoState::NotSupported in history.
    let m2_profile = json!({
        "schema_version": 1,
        "id": "m2-exec",
        "name": "M2 Exec",
        "rules": [
            {
                "id": "r-list",
                "name": "Make List",
                "enabled": true,
                "conditions": [{"type": "name_glob", "pattern": "*.txt", "case_sensitive": false}],
                "actions": [
                    {
                        "type": "create_list",
                        "destination": list_dest,
                        "format": "txt",
                        "conflict_policy": "rename_new",
                        "on_error": "stop"
                    },
                    {
                        "type": "change_properties",
                        "read_only": true,
                        "hidden": null,
                        "modified_unix_seconds": null,
                        "on_error": "stop"
                    }
                ]
            }
        ]
    });
    let _ = host.save_profile(&m2_profile.to_string(), true, saved.json.as_deref())?;
    let note = f.0.join("alpha.txt");
    fs::write(&note, b"hello m2")?;

    let preview2 = host
        .drop_paths(vec![note.clone()], true, &mut notes)
        .ok_or("expected preview for M2 exec")?;
    assert_eq!(preview2.chains.len(), 1);
    assert!(!preview2.chains[0].requires_high_risk_approval);
    assert!(matches!(
        preview2.chains[0].steps[0].output,
        PlanOutput::BatchAggregate(_)
    ));
    assert_eq!(
        preview2.chains[0].steps[1].output,
        PlanOutput::SideEffectOnly
    );

    let executed = host.approve_pending_drop(&preview2.id, vec![0], vec![], &mut notes)?;
    assert_eq!(executed.chains[0].status, "succeeded");
    assert!(out_dir.join("files.txt").is_file());
    assert!(fs::metadata(&note)?.permissions().readonly());
    // Clear read-only via Windows FilePropertiesProvider before TempDir cleanup.
    {
        let platform = WindowsM2Services::new();
        hajimi_platform::FilePropertiesProvider::change_properties(
            &platform,
            &note,
            &hajimi_platform::FilePropertiesUpdate {
                read_only: Some(false),
                hidden: None,
                modified_unix_seconds: None,
            },
        )
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    }

    let rows = host.history(Default::default())?;
    let serialized = serde_json::to_value(&rows)?;
    let succeeded: Vec<_> = serialized
        .as_array()
        .ok_or("rows array")?
        .iter()
        .filter(|r| r["status"] == "succeeded")
        .collect();
    assert_eq!(succeeded.len(), 2);
    for row in succeeded {
        assert_eq!(row["undo_state"], "not_supported");
    }
    assert!(rows.iter().any(|r| r.undo_state == UndoState::NotSupported));
    Ok(())
}

#[test]
fn s5_r3_p0_3_host_drop_blocks_crafted_join_manifest_listing_app_files() -> Result {
    use hajimi_core::fs_ops::manifest;

    let f = Fixture::new()?;
    let out_dir = f.0.join("out");
    fs::create_dir(&out_dir)?;
    let mut host = Host::open(f.1.clone())?;
    let saved = host.profile_state()?;
    let join_profile = json!({
        "schema_version": 1,
        "id": "join-guard",
        "name": "Join Guard",
        "rules": [
            {
                "id": "r-join",
                "name": "Join",
                "enabled": true,
                "target_kind": "file",
                "filter_mode": "all",
                "conditions": [],
                "actions": [
                    {
                        "type": "join",
                        "destination": out_dir.join("joined.bin").to_string_lossy().replace('\\', "/"),
                        "delete_parts": true,
                        "conflict_policy": "skip",
                        "on_error": "stop"
                    }
                ]
            }
        ]
    });
    let _ = host.save_profile(&join_profile.to_string(), true, saved.json.as_deref())?;
    let fs_plat = WindowsFs::new();
    let sha_bytes = |bytes: &[u8], tag: &str| -> Result<String> {
        let tmp = out_dir.join(format!("{tag}.tmp"));
        fs::write(&tmp, bytes)?;
        let m = manifest(&fs_plat, &tmp).map_err(|k| format!("{k:?}"))?;
        fs::remove_file(&tmp)?;
        let digest = m.entries[Path::new("")].sha256.ok_or("missing sha256")?;
        Ok(digest.iter().map(|x| format!("{x:02x}")).collect())
    };
    let profile_bytes = fs::read(&f.1.profile)?;
    let db_bytes = fs::read(&f.1.history)?;
    let mut combined = profile_bytes.clone();
    combined.extend_from_slice(&db_bytes);
    let total_sha = sha_bytes(&combined, "combined")?;
    let profile_sha = sha_bytes(&profile_bytes, "profile")?;
    let db_sha = sha_bytes(&db_bytes, "history")?;
    let chunk_bytes = (profile_bytes.len().max(db_bytes.len()) as u64).max(4096);
    let manifest_path = f.1.profile.with_file_name("evil.hajimi.parts.json");
    let manifest_json = json!({
        "schema_version": 1,
        "original_filename": "joined.bin",
        "total_bytes": combined.len(),
        "chunk_bytes": chunk_bytes,
        "sha256": total_sha,
        "parts": [
            {
                "index": 1,
                "filename": f.1.profile.file_name().and_then(|n| n.to_str()).unwrap_or("profile.json"),
                "size": profile_bytes.len(),
                "sha256": profile_sha
            },
            {
                "index": 2,
                "filename": f.1.history.file_name().and_then(|n| n.to_str()).unwrap_or("history.sqlite"),
                "size": db_bytes.len(),
                "sha256": db_sha
            }
        ]
    });
    fs::write(&manifest_path, manifest_json.to_string())?;
    let mut notes = Notices::default();
    let dropped = host.drop_paths(vec![manifest_path], true, &mut notes);
    assert!(dropped.is_none());
    assert!(f.1.profile.is_file());
    assert!(f.1.history.is_file());
    assert!(!out_dir.join("joined.bin").exists());

    // Also verify an unlocked protected file (profile.json alone with a decoy sibling) is blocked.
    let decoy_path = f.1.profile.with_file_name("decoy.part0001");
    fs::write(&decoy_path, b"decoy-part")?;
    let mut decoy_combined = b"decoy-part".to_vec();
    decoy_combined.extend_from_slice(&profile_bytes);
    let decoy_manifest = f.1.profile.with_file_name("decoy.hajimi.parts.json");
    let decoy_json = json!({
        "schema_version": 1,
        "original_filename": "joined2.bin",
        "total_bytes": decoy_combined.len(),
        "chunk_bytes": (profile_bytes.len() as u64).max(4096),
        "sha256": sha_bytes(&decoy_combined, "decoy_combined")?,
        "parts": [
            {
                "index": 1,
                "filename": "decoy.part0001",
                "size": 10,
                "sha256": sha_bytes(b"decoy-part", "decoy_part")?
            },
            {
                "index": 2,
                "filename": f.1.profile.file_name().and_then(|n| n.to_str()).unwrap_or("profile.json"),
                "size": profile_bytes.len(),
                "sha256": profile_sha
            }
        ]
    });
    fs::write(&decoy_manifest, decoy_json.to_string())?;
    assert_eq!(
        host.apply(
            "join-guard",
            std::slice::from_ref(&decoy_manifest),
            &mut notes,
            false
        ),
        vec![Outcome::Failed]
    );
    let dropped2 = host.drop_paths(vec![decoy_manifest], true, &mut notes);
    assert!(dropped2.is_none());
    assert!(f.1.profile.is_file());
    assert!(!out_dir.join("joined.bin").exists());
    assert!(!out_dir.join("joined2.bin").exists());
    Ok(())
}
#[test]
fn vault_copies_are_protected_outside_active_data_root() -> Result {
    let f = Fixture::new()?;
    let copy = f.0.join("inbox/Credentials.HjVault");
    let input = f.0.join("inbox/in.txt");
    fs::write(&copy, "fixture")?;
    fs::write(&input, "keep")?;
    let mut host =
        Host::open_with_store(f.1.clone(), hajimi_platform::mock::MockPlatform::default())?;
    let mut notes = Notices::default();
    assert!(host
        .drop_paths(vec![copy.clone()], true, &mut notes)
        .is_none());
    assert_eq!(
        host.request(f.request(&[&copy]), &mut notes),
        Response::RunPaths {
            outcomes: vec![Outcome::Failed]
        }
    );
    f.profile(json!({"type":"rename","template":"credentials.hjvault.enabled"}))?;
    assert_eq!(
        host.request(Request::ReloadConfig {}, &mut notes),
        Response::Reloaded {}
    );
    assert_eq!(
        host.request(f.request(&[&input]), &mut notes),
        Response::RunPaths {
            outcomes: vec![Outcome::Failed]
        }
    );
    assert_eq!(fs::read(copy)?, b"fixture");
    assert_eq!(fs::read(input)?, b"keep");
    Ok(())
}

#[test]
fn vault_delegation_cannot_run_system_credentials_on_an_unrelated_host() -> Result {
    use hajimi_platform::{mock::MockPlatform, SecretStore};
    let f = Fixture::new()?;
    let input = f.0.join("source.txt");
    let other = f.0.join("other.bin");
    let encrypted = f.0.join("sealed.enc");
    fs::write(&input, b"sample")?;
    fs::write(&other, b"ordinary")?;
    fs::write(&f.1.profile, json!({"schema_version":1,"id":"docs","name":"Docs","rules":[
        {"id":"enc","name":"Encrypt","conditions":[{"type":"name_glob","pattern":"*.txt"}],
         "actions":[{"type":"encrypt","destination":encrypted,"secret_ref":"test.ref","delete_source":false}]},
        {"id":"plain","name":"Rename","conditions":[{"type":"name_glob","pattern":"*.bin"}],
         "actions":[{"type":"rename","template":"sorted.bin"}]}
    ]}).to_string())?;
    let mut system = MockPlatform::default();
    system.set_secret("test.ref", b"system-only")?;
    let mut installed = f.1.clone();
    installed.mode = Mode::Installed;
    let mut host = Host::open_with_store(installed, system)?;
    let request = |path: &Path| Request::RunVaultPaths {
        config: WirePath::from_path(&f.1.profile),
        profile_id: "docs".into(),
        paths: vec![WirePath::from_path(path)],
    };
    let mut notes = Notices::default();
    assert_eq!(
        host.request(request(&input), &mut notes),
        Response::RunPaths {
            outcomes: vec![Outcome::Failed]
        }
    );
    assert!(!encrypted.exists());
    assert!(
        matches!(host.request(request(&other), &mut notes), Response::RunPaths{outcomes} if matches!(outcomes.as_slice(),[Outcome::Applied{..}]))
    );
    assert!(f.0.join("sorted.bin").is_file());
    Ok(())
}

#[test]
fn vault_locked_review_and_auto_watch_do_not_use_a_matching_system_secret() -> Result {
    use hajimi_platform::{mock::MockPlatform, SecretStore};
    let f = Fixture::new()?;
    let encrypted = f.0.join("output.enc");
    f.profile(json!({"type":"encrypt","destination":encrypted,"secret_ref":"test.ref","delete_source":false}))?;
    let mut system = MockPlatform::default();
    system.set_secret("test.ref", b"system-only")?;
    let mut host = Host::open_with_store(f.1.clone(), system)?;
    let mut watch = WatchFolder {
        id: "inbox".into(),
        profile_id: "docs".into(),
        path: f.0.join("inbox"),
        mode: hajimi_core::MonitorMode::Review,
        recursive: false,
    };
    fs::write(watch.path.join("review.txt"), "fixture")?;
    host.save_watches(vec![], vec![watch.clone()])?;
    scan(&mut host)?;
    let id = host.ledger.pending_reviews(10, 0)?[0].id;
    let preview = host.inspect_review(id)?;
    host.credentials.create(b"fixture").map_err(|e| e.key)?;
    host.credentials.lock().map_err(|e| e.key)?;
    let result = host.approve_review(id, &preview.id, false)?;
    assert_eq!(result.chains[0].steps[0].message.key, "vault.locked");
    let old = watch.clone();
    watch.mode = hajimi_core::MonitorMode::Auto;
    host.save_watches(vec![old], vec![watch.clone()])?;
    fs::write(watch.path.join("auto.txt"), "fixture")?;
    scan(&mut host)?;
    let rows = host
        .ledger
        .history(&hajimi_core::ledger::HistoryQuery::default())?;
    assert!(rows
        .iter()
        .any(|record| record.data.source.path.ends_with("auto.txt")
            && record.data.message.key == "vault.locked"));
    assert!(!encrypted.exists());
    Ok(())
}

#[test]
fn vault_execution_uses_live_session_for_preview_pipe_and_watch() -> Result {
    use hajimi_platform::{mock::MockPlatform, SecretStore};
    let f = Fixture::new()?;
    let input = f.0.join("inbox/source.txt");
    let encrypted = f.0.join("sealed.enc");
    fs::write(&input, b"sample")?;
    f.profile(json!({"type":"encrypt","destination":encrypted,"secret_ref":"test.ref","delete_source":false}))?;
    let mut system = MockPlatform::default();
    system.set_secret("test.ref", b"system-only")?;
    let mut host = Host::open_with_store(f.1.clone(), system)?;
    let mut notes = Notices::default();
    assert!(host
        .services
        .get_secret("test.ref")
        .map_err(|e| e.key)?
        .is_some_and(|s| s.as_slice() == b"system-only"));
    let preview = host
        .drop_paths(vec![input.clone()], true, &mut notes)
        .ok_or("preview")?;
    host.credentials
        .create(b"fixture-master")
        .map_err(|e| e.key)?;
    assert!(host
        .services
        .get_secret("test.ref")
        .map_err(|e| e.key)?
        .is_none());
    host.credentials
        .with_store(|s| {
            s.set_secret("test.ref", b"portable-only")
                .map_err(hajimi_platform::platform_error_to_localized)
        })
        .map_err(|e| e.key)?;
    host.credentials.lock().map_err(|e| e.key)?;
    let report = host
        .approve_pending_drop(&preview.id, vec![0], vec![], &mut notes)
        .map_err(io::Error::other)?;
    assert_eq!(report.chains[0].steps[0].message.key, "vault.locked");
    assert_eq!(
        host.request(f.request(&[&input]), &mut notes),
        Response::RunPaths {
            outcomes: vec![Outcome::Failed]
        }
    );
    assert!(!encrypted.exists());
    host.credentials
        .unlock(b"fixture-master")
        .map_err(|e| e.key)?;
    for mode in ["pipe", "preview", "watch"] {
        match mode {
            "pipe" => {
                let request = Request::RunVaultPaths {
                    config: WirePath::from_path(&f.1.profile),
                    profile_id: "docs".into(),
                    paths: vec![WirePath::from_path(&input)],
                };
                assert!(
                    matches!(host.request(request, &mut notes),Response::RunPaths{outcomes} if matches!(outcomes.as_slice(), [Outcome::Applied {..}]))
                );
            }
            "preview" => {
                let preview = host
                    .drop_paths(vec![input.clone()], true, &mut notes)
                    .ok_or("preview")?;
                host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes)
                    .map_err(io::Error::other)?;
            }
            _ => {
                host.save_watches(
                    vec![],
                    vec![WatchFolder {
                        id: "inbox".into(),
                        profile_id: "docs".into(),
                        path: f.0.join("inbox"),
                        mode: hajimi_core::MonitorMode::Auto,
                        recursive: false,
                    }],
                )?;
                fs::write(&input, b"watch sample")?;
                scan(&mut host)?;
            }
        }
        let decoded = f.0.join(format!("{mode}.txt"));
        hajimi_core::crypto::decrypt_file(
            &WindowsFs::new(),
            &encrypted,
            &decoded,
            b"portable-only",
            &Default::default(),
            &mut NoCancellation,
        )?;
        assert_eq!(fs::read(decoded)?, fs::read(&input)?);
        fs::remove_file(&encrypted)?;
    }
    host.credentials.shutdown();
    assert!(host.services.get_secret("test.ref").is_err());
    assert!(host.credentials.unlock(b"fixture-master").is_err());
    drop(host);
    let reopened = Host::open_with_store(f.1.clone(), MockPlatform::default())?;
    assert_eq!(
        reopened.services.get_secret("test.ref").err(),
        Some(LocalizedMessage::new("vault.locked"))
    );
    reopened
        .credentials
        .unlock(b"fixture-master")
        .map_err(|e| e.key)?;
    assert!(reopened
        .services
        .get_secret("test.ref")
        .map_err(|e| e.key)?
        .is_some_and(|s| s.as_slice() == b"portable-only"));
    Ok(())
}

#[test]
fn s5_r4_safe_services_and_risk_gate() -> Result {
    use hajimi_platform::{mock::MockPlatform, SecretStore};
    for mode in ["watch", "drop", "online"] {
        let f = Fixture::new()?;
        let input = f.0.join("inbox/note.txt");
        let link = f.0.join("note.lnk");
        let encrypted = f.0.join("note.enc");
        fs::write(&input, b"safe input")?;
        let profile = json!({"schema_version":1,"id":"docs","name":"Docs","rules":[
            {"id":"safe","name":"Safe","conditions":[{"type":"name_glob","pattern":"*.txt"}],"actions":[
            {"type":"copy_to_clipboard","mode":"paths"},
            {"type":"create_shortcut","destination":link,"arguments":"","description":""},
            {"type":"encrypt","destination":encrypted,"secret_ref":"test-only","delete_source":false}]},
            {"id":"print","name":"Print","conditions":[{"type":"name_glob","pattern":"*.pdf"}],"actions":[{"type":"print"}]}]});
        fs::write(&f.1.profile, profile.to_string())?;
        let mut host = Host::open(f.1.clone())?;
        let mut mock = MockPlatform::default();
        mock.set_secret("test-only", b"isolated-test")?;
        let services = std::sync::Arc::new(mock);
        host.with_test_m2_services(services.clone());
        let risk = f.0.join("inbox/print.pdf");
        fs::write(&risk, b"test")?;
        let mut notes = Notices::default();
        match mode {
            "watch" => {
                host.save_watches(
                    vec![],
                    vec![WatchFolder {
                        id: "inbox".into(),
                        profile_id: "docs".into(),
                        path: f.0.join("inbox"),
                        mode: hajimi_core::MonitorMode::Auto,
                        recursive: false,
                    }],
                )?;
                scan(&mut host)?;
                assert_eq!(host.ledger.pending_review_count()?, 1);
            }
            "drop" => {
                assert!(host
                    .drop_paths(vec![input.clone()], false, &mut notes)
                    .is_none());
                assert_eq!(notes.reviews, 0);
                let preview = host
                    .drop_paths(vec![risk.clone()], false, &mut notes)
                    .ok_or("print preview")?;
                assert!(preview.chains[0].requires_high_risk_approval);
                assert_eq!(
                    host.approve_pending_drop(&preview.id, vec![0], vec![], &mut notes)
                        .err(),
                    Some("drop.approval_required")
                );
            }
            _ => {
                let Response::RunPaths { outcomes } =
                    host.request(f.request(&[&risk, &input]), &mut notes)
                else {
                    return Err("rejected".into());
                };
                assert_eq!(outcomes[0], Outcome::NeedsReview);
                assert!(matches!(outcomes[1], Outcome::Applied { .. }));
            }
        }
        assert_eq!(services.recorded_clipboard().len(), 1, "{mode}");
        assert!(services.recorded_prints().is_empty());
        assert!(fs::read(link)?.windows(8).any(|v| v == b"MOCK-LNK"));
        assert!(fs::read(encrypted)?.starts_with(b"HJENC"));
        assert_eq!(fs::read(input)?, b"safe input");
    }
    Ok(())
}

// 修改点(Step 2 目录监控根因修复): 验证 Review 拒绝后切 Auto、修改规则自动重扫、以及降级目录恢复。
#[test]
fn watch_mode_switch_rule_update_and_rescan_recover_suppressed_and_degraded_folders() -> Result {
    use hajimi_core::MonitorMode::{Auto, Review};
    let f = Fixture::new()?;
    let inbox = f.0.join("inbox");
    let sorted = f.0.join("sorted");
    fs::create_dir(&sorted)?;
    let dst = sorted
        .join("{name}.{ext}")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(
        &f.1.profile,
        json!({
            "schema_version": 1,
            "id": "docs",
            "name": "Docs",
            "rules": [
                {"id":"r1","name":"Txt","enabled":true,"conditions":[{"type":"extension","values":["txt"]}],"actions":[{"type":"move","destination":dst}]}
            ]
        })
        .to_string(),
    )?;

    let mut host = Host::open(f.1.clone())?;
    let mut folder = WatchFolder {
        id: "w1".into(),
        profile_id: "docs".into(),
        path: inbox.clone(),
        mode: Review,
        recursive: false,
    };
    host.save_watches(vec![], vec![folder.clone()])?;

    // 1. Review 模式下收集并拒绝文件，随后切换到 Auto：原文件不再被 watch_receipts / seen_emitted 永久屏蔽。
    let first = inbox.join("alpha.txt");
    fs::write(&first, "alpha")?;
    scan(&mut host)?;
    let reviews = host.ledger.pending_reviews(10, 0)?;
    assert_eq!(reviews.len(), 1);
    host.reject_review(reviews[0].id)?;

    let prev = folder.clone();
    folder.mode = Auto;
    host.save_watches(vec![prev], vec![folder.clone()])?;
    let mut notes = Notices::default();
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(110));
        host.tick(false, &mut notes);
    }
    assert!(notes.applied >= 1, "expected auto-applied notification");
    assert_eq!(fs::read(sorted.join("alpha.txt"))?, b"alpha");
    assert!(!first.exists());

    // 2. 不匹配规则的文件先被扫描进 seen_emitted；新增匹配规则保存后，绑定目录自动重扫并整理。
    let second = inbox.join("beta.log");
    fs::write(&second, "beta")?;
    scan(&mut host)?;
    assert!(second.exists());

    let expected_json = host.profile_state()?.json;
    let updated_profile = json!({
        "schema_version": 1,
        "id": "docs",
        "name": "Docs",
        "rules": [
            {"id":"r1","name":"Txt","enabled":true,"conditions":[{"type":"extension","values":["txt"]}],"actions":[{"type":"move","destination":dst}]},
            {"id":"r2","name":"Log","enabled":true,"conditions":[{"type":"extension","values":["log"]}],"actions":[{"type":"move","destination":dst}]}
        ]
    })
    .to_string();
    host.save_profile(&updated_profile, false, expected_json.as_deref())?;
    let mut notes2 = Notices::default();
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(110));
        host.tick(false, &mut notes2);
    }
    assert!(notes2.applied >= 1);
    assert_eq!(fs::read(sorted.join("beta.log"))?, b"beta");
    assert!(!second.exists());

    // 3. 缺失目录启动时暴露在 degraded_ids 中，目录恢复后调用 rescan_watches 即可清除降级状态。
    let offline = f.0.join("offline");
    fs::create_dir(&offline)?;
    let offline_watch = WatchFolder {
        id: "w-offline".into(),
        profile_id: "docs".into(),
        path: offline.clone(),
        mode: Auto,
        recursive: false,
    };
    host.save_watches(vec![folder.clone()], vec![folder, offline_watch])?;
    drop(host);
    fs::remove_dir(&offline)?;

    let mut reopened = Host::open(f.1.clone())?;
    let state_json = serde_json::to_value(reopened.watches()?)?;
    assert_eq!(state_json["degraded_ids"], json!(["w-offline"]));

    fs::create_dir(&offline)?;
    let recovered_json = serde_json::to_value(reopened.rescan_watches()?)?;
    assert_eq!(recovered_json["degraded_ids"], json!([]));
    Ok(())
}

// 修改点(Step 5 历史记录补全): 验证拖放未匹配、预览取消、监控自动未匹配与 .dropitignore 忽略均写入观测历史、
// 重扫不重复刷屏、状态分组筛选精确且混合批次撤销 100% 不受影响。
#[test]
fn history_records_unmatched_ignored_and_rejected_without_affecting_undo() -> Result {
    use hajimi_core::ledger::{ActionStatus, HistoryStatusGroup};
    use hajimi_core::MonitorMode::Auto;

    let f = Fixture::new()?;
    let inbox = f.0.join("inbox");
    let sorted = f.0.join("sorted");
    fs::create_dir(&sorted)?;
    let dst = sorted
        .join("{name}.{ext}")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(
        &f.1.profile,
        json!({
            "schema_version": 1,
            "id": "docs",
            "name": "Docs",
            "rules": [
                {"id":"r1","name":"Txt","enabled":true,"conditions":[{"type":"extension","values":["txt"]}],"actions":[{"type":"move","destination":dst}]}
            ]
        })
        .to_string(),
    )?;

    let mut host = Host::open(f.1.clone())?;

    // 1. 拖放混合批次：1 个匹配 (.txt) + 1 个未匹配 (.bin)
    let matched_drop = f.0.join("match.txt");
    let unmatched_drop = f.0.join("unknown.bin");
    fs::write(&matched_drop, "matched")?;
    fs::write(&unmatched_drop, "unmatched")?;
    let mut notes = Notices::default();
    assert!(host
        .drop_paths(
            vec![matched_drop.clone(), unmatched_drop.clone()],
            false,
            &mut notes
        )
        .is_none());
    assert!(notes.history_changed);
    assert!(sorted.join("match.txt").exists());
    assert!(unmatched_drop.exists());

    // 撤销刚才执行 run 不受观测记录影响
    let executed_rows = host.history(operations::Filter {
        status_group: HistoryStatusGroup::Executed,
        ..Default::default()
    })?;
    let exec_run_id = serde_json::to_value(&executed_rows[0])?["run_id"]
        .as_i64()
        .ok_or("run_id")?;
    let undo_out = host.undo_history(exec_run_id, None)?;
    assert_eq!(undo_out.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(&matched_drop)?, b"matched");

    // 2. 强制预览后点击取消：写入 _rejected 观测记录
    let cancel_file = f.0.join("cancel.txt");
    fs::write(&cancel_file, "stay")?;
    let preview = host
        .drop_paths(vec![cancel_file.clone()], true, &mut Notices::default())
        .ok_or("preview")?;
    host.reject_pending_drop(&preview.id)?;
    assert!(cancel_file.exists());

    // 3. 目录监控自动模式：.bin 未匹配 + .bak 命中 .dropitignore + .tmp 系统临时文件不入历史
    let folder = WatchFolder {
        id: "w1".into(),
        profile_id: "docs".into(),
        path: inbox.clone(),
        mode: Auto,
        recursive: false,
    };
    host.save_watches(vec![], vec![folder.clone()])?;
    host.save_ignore(&folder, None, "*.bak")?;
    fs::write(inbox.join("watch_unmatched.bin"), "u")?;
    fs::write(inbox.join("watch_ignored.bak"), "i")?;
    fs::write(inbox.join("temp.tmp"), "t")?;
    scan(&mut host)?;
    // 再次扫描确认不重复刷屏
    scan(&mut host)?;

    let obs_rows = host.history(operations::Filter {
        status_group: HistoryStatusGroup::UnmatchedIgnored,
        ..Default::default()
    })?;
    let obs_json = serde_json::to_value(&obs_rows)?;
    let arr = obs_json.as_array().ok_or("obs array")?;
    // 共 4 条：拖放 unknown.bin(_unmatched)、预览取消 cancel.txt(_rejected)、监控 watch_unmatched.bin(_unmatched)、监控 watch_ignored.bak(_ignored)
    assert_eq!(arr.len(), 4, "obs rows: {obs_json}");
    let rules: Vec<&str> = arr.iter().filter_map(|row| row["rule"].as_str()).collect();
    assert_eq!(rules.iter().filter(|&&r| r == "_unmatched").count(), 2);
    assert_eq!(rules.iter().filter(|&&r| r == "_ignored").count(), 1);
    assert_eq!(rules.iter().filter(|&&r| r == "_rejected").count(), 1);
    for row in arr {
        assert_eq!(row["phase"], "observation");
        assert_eq!(row["undo_state"], "not_applied");
        assert!(!row["source"].as_str().unwrap_or("").ends_with("temp.tmp"));
    }
    Ok(())
}

// 修改点(P1 暂停态与备份恢复不变量回归测试):
// 1) set_paused(false) 仅切换启停并触发 rescan，不提前消费 poll_and_schedule 吞掉后续 tick 的 Notices；
// 2) restore_catalog_snapshot 通过 Config::load 恢复配置时不提前触发 rescan。
#[test]
fn set_paused_preserves_notices_and_restore_does_not_trigger_rescan() -> Result {
    use hajimi_core::MonitorMode::Auto;

    let f = Fixture::new()?;
    let inbox = f.0.join("inbox");
    let sorted = f.0.join("sorted");
    fs::create_dir(&sorted)?;
    let dst = sorted
        .join("{name}.{ext}")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(
        &f.1.profile,
        json!({
            "schema_version": 1,
            "id": "docs",
            "name": "Docs",
            "rules": [
                {"id":"r1","name":"Txt","enabled":true,"conditions":[{"type":"extension","values":["txt"]}],"actions":[{"type":"move","destination":dst}]}
            ]
        })
        .to_string(),
    )?;

    let mut host = Host::open(f.1.clone())?;
    let folder = WatchFolder {
        id: "w1".into(),
        path: inbox.clone(),
        profile_id: "docs".into(),
        mode: Auto,
        recursive: false,
    };
    host.save_watches(vec![], vec![folder.clone()])?;

    // 暂停后写入文件，调用 set_paused(false) 不应吞掉待执行项与通知，由后续 tick 正常执行并回报 applied >= 1。
    host.set_paused(true)?;
    assert!(host.paused());
    let file = inbox.join("resume_me.txt");
    fs::write(&file, "after-resume")?;
    host.set_paused(false)?;
    assert!(!host.paused());
    assert!(
        file.exists(),
        "set_paused(false) must not synchronously consume poll_and_schedule and drop Notices"
    );

    let mut notes = Notices::default();
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(110));
        host.tick(false, &mut notes);
    }
    assert!(notes.applied >= 1);
    assert!(notes.history_changed);
    assert_eq!(fs::read(sorted.join("resume_me.txt"))?, b"after-resume");

    // 备份恢复走 Config::load 后不应在未 tick/未显式扫描前提前把现有文件装进待处理或待审队列。
    let restore_file = inbox.join("on_restore.txt");
    fs::write(&restore_file, "wait-for-review")?;
    let profile: hajimi_core::Profile = serde_json::from_str(&fs::read_to_string(&f.1.profile)?)?;
    host.replace_full_backup_state(crate::backup::BackupBundle {
        schema_version: crate::backup::BACKUP_SCHEMA_VERSION,
        exported_at_ms: now_ms(),
        selected_profile_id: Some("docs".into()),
        profiles: vec![profile],
        floating: crate::drop_window::FloatingSettings::default(),
        startup: crate::startup::StartupConfig::default(),
        language: None,
        watches: vec![folder],
    })
    .map_err(io::Error::other)?;
    // 紧接着立即做一次不等待 30s 的 poll（此时未调用 rescan），不应产生任何新待审项。
    let mut after_restore_notes = Notices::default();
    host.tick(false, &mut after_restore_notes);
    assert_eq!(after_restore_notes.reviews, 0);
    assert_eq!(host.ledger.pending_review_count()?, 0);
    Ok(())
}

// 修改点(安全删除配置): 验证监控引用与未决待审引用阻断删除、已决待审不阻断、删除后 CLI 不误认原路径、
// 旧预览失效、历史/撤销/其他配置与用户文件完好保留。
#[test]
fn delete_profile_blocks_watch_and_pending_review_refs_and_preserves_history_and_cli_safety(
) -> Result {
    use hajimi_core::MonitorMode::Paused;

    let f = Fixture::new()?;
    let inbox = f.0.join("inbox");
    let mut host = Host::open(f.1.clone())?;
    let mut notes = Notices::default();

    // 1. 新增第二份配置 photos（落盘至 profile-1.json），再切回 docs（profile.json）。
    let base_state = host.profile_state()?;
    let photos_json = json!({
        "schema_version": 1,
        "id": "photos",
        "name": "Photos",
        "rules": [{
            "id": "r-photo",
            "name": "Rename Photo",
            "actions": [{"type": "rename", "template": "photo-{filename}"}]
        }]
    })
    .to_string();
    let after_create = host.save_profile(&photos_json, true, base_state.json.as_deref())?;
    let docs_state = host.select_profile("docs", after_create.json.as_deref())?;

    // 2. 使用 docs 执行一条真实整理动作（用于验证删除后历史查询与撤销不受影响），并生成一条未决待审项。
    let normal_file = f.0.join("keep_me.txt");
    let risky_file = f.0.join("alert.pdf.exe");
    fs::write(&normal_file, b"original-data")?;
    fs::write(&risky_file, b"risky-data")?;
    let run_resp = host.request(f.request(&[&normal_file, &risky_file]), &mut notes);
    let run_id = match run_resp {
        Response::RunPaths { outcomes } => match &outcomes[0] {
            Outcome::Applied { run_id } => *run_id,
            other => return Err(format!("unexpected outcome: {other:?}").into()),
        },
        other => return Err(format!("unexpected response: {other:?}").into()),
    };
    let renamed_file = f.0.join("sorted.txt");
    assert_eq!(fs::read(&renamed_file)?, b"original-data");
    assert_eq!(host.ledger.pending_review_count()?, 1);
    let review_id = host.ledger.pending_reviews(10, 0)?[0].id;

    // 3. 绑定即使处于 Paused 的监控目录到 docs -> 必须拒绝删除并回报 rules.delete_in_use_watches。
    let watch_docs = WatchFolder {
        id: "w-docs".into(),
        path: inbox.clone(),
        profile_id: "docs".into(),
        mode: Paused,
        recursive: false,
    };
    host.save_watches(vec![], vec![watch_docs.clone()])?;
    let err_watch = host
        .delete_profile("docs", docs_state.json.as_deref())
        .err()
        .ok_or("expected watch ref rejection")?;
    assert_eq!(err_watch.message.key, "rules.delete_in_use_watches");
    assert_eq!(err_watch.message.params.get("count"), Some(&json!(1)));
    assert!(f.1.profile.is_file());

    // 4. 改绑监控到 photos 后，仍存在 docs 的未决待审项 -> 必须拒绝删除并回报 rules.delete_in_use_reviews。
    let watch_photos = WatchFolder {
        id: "w-docs".into(),
        path: inbox.clone(),
        profile_id: "photos".into(),
        mode: Paused,
        recursive: false,
    };
    host.save_watches(vec![watch_docs], vec![watch_photos])?;
    let err_review = host
        .delete_profile("docs", docs_state.json.as_deref())
        .err()
        .ok_or("expected pending review ref rejection")?;
    assert_eq!(err_review.message.key, "rules.delete_in_use_reviews");
    assert_eq!(err_review.message.params.get("count"), Some(&json!(1)));
    assert!(f.1.profile.is_file());

    // 5. 生成一条属于 docs 的内存拖放预览，并拒绝/结案该待审项；随后删除 docs 应成功并切换到 photos。
    let drop_file = f.0.join("pending.txt");
    fs::write(&drop_file, b"wait")?;
    let old_preview = host
        .drop_paths(vec![drop_file.clone()], true, &mut notes)
        .ok_or("expected preview")?;
    host.reject_review(review_id)?;
    assert_eq!(host.ledger.pending_review_count()?, 0);

    let after_delete = host.delete_profile("docs", docs_state.json.as_deref())?;
    assert!(!f.1.profile.exists());
    assert_eq!(
        serde_json::to_value(&after_delete)?["profiles"],
        json!([["photos", "Photos"]])
    );
    assert_eq!(host.config.catalog.selected(), Some("photos"));

    // 6. 原 docs 预览必须失效，禁止误执行（即便勾选全部高危确认也会因 drop.profile_changed 拒绝）。
    assert_eq!(
        host.approve_pending_drop(&old_preview.id, vec![0], vec![0], &mut notes)
            .err(),
        Some("drop.profile_changed")
    );
    assert_eq!(fs::read(&drop_file)?, b"wait");

    // 7. CLI 请求指向已删除的 profile.json（无论传 docs 还是 photos，哪怕有人手工放回文件）都必须被拒绝；
    //    但指向保留的 profile-1.json 的 photos 请求依然正常可信。
    let slot1 = f.1.root.join("profile-1.json");
    let cli_file = f.0.join("pic.txt");
    fs::write(&cli_file, b"pic")?;
    for fake_id in ["docs", "photos"] {
        assert_eq!(
            host.request(
                Request::RunPaths {
                    config: WirePath::from_path(&f.1.profile),
                    profile_id: fake_id.into(),
                    paths: vec![WirePath::from_path(&cli_file)],
                },
                &mut notes,
            ),
            Response::Rejected {
                reason: Rejection::ProfileMismatch
            }
        );
    }
    fs::copy(&slot1, &f.1.profile)?;
    assert_eq!(
        host.request(
            Request::RunPaths {
                config: WirePath::from_path(&f.1.profile),
                profile_id: "photos".into(),
                paths: vec![WirePath::from_path(&cli_file)],
            },
            &mut notes,
        ),
        Response::Rejected {
            reason: Rejection::ProfileMismatch
        }
    );
    fs::remove_file(&f.1.profile)?;

    assert!(matches!(
        host.request(
            Request::RunPaths {
                config: WirePath::from_path(&slot1),
                profile_id: "photos".into(),
                paths: vec![WirePath::from_path(&cli_file)],
            },
            &mut notes,
        ),
        Response::RunPaths { .. }
    ));
    assert_eq!(fs::read(f.0.join("photo-pic.txt"))?, b"pic");

    // 8. 已删除配置的历史记录仍可查询且支持条件撤销，用户文件被安全还原。
    let history = host.history(operations::Filter {
        run: Some(run_id),
        ..Default::default()
    })?;
    assert!(!history.is_empty());
    let undo = host.undo_history(run_id, None)?;
    assert_eq!(undo.results.len(), 1);
    assert_eq!(fs::read(&normal_file)?, b"original-data");
    assert!(!renamed_file.exists());

    // 9. 重启 Host 后监控绑定与保留配置完全正常。
    drop(host);
    let reopened = Host::open(f.1.clone())?;
    assert_eq!(reopened.config.catalog.selected(), Some("photos"));
    assert_eq!(reopened.watches_snapshot().len(), 1);
    assert_eq!(reopened.watches_snapshot()[0].profile_id, "photos");
    Ok(())
}

fn dedup_preview(f: &Fixture, host: &mut Host) -> Result<String> {
    let id = host.begin_dedup_scan();
    let report = scan_duplicates_in_roots(&f.1.root, vec![f.0.join("inbox")], true, 1, &id)
        .map_err(hajimi_core::CoreError::from)?;
    let preview = host.finish_dedup_scan(id, report)?;
    let json = serde_json::to_value(&preview)?;
    assert!(json["groups"].is_array());
    assert!(json["groups"][0]["files"][0].get("scanned").is_none());
    Ok(preview.scan_id)
}

#[test]
fn dedup_host_rejects_unbound_stale_all_and_missing_keep() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let a = f.0.join("inbox").join("a.txt");
    let b = f.0.join("inbox").join("b.txt");
    let other = f.0.join("other.txt");
    for path in [&a, &b, &other] {
        fs::write(path, "same")?;
    }
    let platform =
        WindowsFs::with_trash_provider(Box::new(DedupBin(f.0.join("unexpected"), a.clone())));
    assert!(host
        .trash_duplicates(&platform, "unknown", vec![b.clone()])
        .is_err());
    let old = host.begin_dedup_scan();
    let id = dedup_preview(&f, &mut host)?;
    let late = scan_duplicates_in_roots(
        &f.1.root,
        vec![f.0.join("inbox")],
        true,
        1,
        &AtomicBool::default(),
    )
    .map_err(hajimi_core::CoreError::from)?;
    assert!(host.finish_dedup_scan(old, late).is_err());
    assert!(host
        .trash_duplicates(&platform, "wrong", vec![b.clone()])
        .is_err());
    assert_eq!(
        host.trash_duplicates(&platform, &id, vec![b.clone(), other])
            .err()
            .ok_or("expected rejection: not scanned")?
            .key,
        "dedup.invalid_target"
    );
    let id = dedup_preview(&f, &mut host)?;
    assert_eq!(
        host.trash_duplicates(&platform, &id, vec![a.clone(), b.clone()])
            .err()
            .ok_or("expected rejection: all")?
            .key,
        "dedup.last_keep_protected"
    );
    let id = dedup_preview(&f, &mut host)?;
    fs::write(&b, "edit")?;
    assert!(host
        .trash_duplicates(&platform, &id, vec![b.clone()])
        .is_err());
    fs::write(&b, "same")?;
    let id = dedup_preview(&f, &mut host)?;
    fs::rename(&a, f.0.join("moved"))?;
    assert!(host
        .trash_duplicates(&platform, &id, vec![b.clone()])
        .is_err());
    assert_eq!(fs::read(b)?, b"same");
    assert!(!f.0.join("unexpected").exists());
    Ok(())
}

// Simulate only the final shell handoff, with a reversible move inside the fixture.
struct DedupBin(PathBuf, PathBuf);
impl hajimi_platform::TrashProvider for DedupBin {
    fn move_to_trash(
        &mut self,
        path: &Path,
    ) -> std::result::Result<(), hajimi_platform::PlatformError> {
        assert!(fs::OpenOptions::new().write(true).open(&self.1).is_err());
        fs::rename(path, &self.0).map_err(|_| {
            hajimi_platform::PlatformError::new(
                hajimi_platform::PlatformOperation::Trash,
                hajimi_platform::PlatformErrorKind::Io,
            )
        })
    }
}

#[test]
fn dedup_host_seals_selection_pins_keeper_and_consumes_preview_once() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let a = f.0.join("inbox").join("a.txt");
    let b = f.0.join("inbox").join("b.txt");
    let bin = f.0.join("bin");
    for path in [&a, &b] {
        fs::write(path, "same")?;
    }
    let id = dedup_preview(&f, &mut host)?;
    let platform = WindowsFs::with_trash_provider(Box::new(DedupBin(bin.clone(), b.clone())));
    let result = host
        .trash_duplicates(&platform, &id, vec![a.clone()])
        .map_err(hajimi_core::CoreError::from)?;
    assert_eq!(
        (
            result.trashed,
            result.failed,
            result.skipped,
            result.reclaimed_bytes
        ),
        (1, 0, 0, 4)
    );
    assert_eq!(fs::read(&b)?, b"same");
    assert_eq!(fs::read(&bin)?, b"same");
    fs::rename(bin, &a)?;
    assert!(host.trash_duplicates(&platform, &id, vec![a]).is_err());
    Ok(())
}

#[test]
fn dedup_cancel_invalidates_scan_and_protects_data_root() -> Result {
    let f = Fixture::new()?;
    let mut host = Host::open(f.1.clone())?;
    let token = host.begin_dedup_scan();
    host.cancel_dedup_scan();
    assert_eq!(
        scan_duplicates_in_roots(&f.1.root, vec![f.0.join("inbox")], true, 1, &token)
            .err()
            .ok_or("expected rejection: cancelled")?
            .key,
        "dedup.cancelled"
    );
    let token = host.begin_dedup_scan();
    assert_eq!(
        scan_duplicates_in_roots(&f.1.root, vec![f.0.clone()], true, 1, &token)
            .err()
            .ok_or("expected rejection: protected")?
            .key,
        "dedup.invalid_root"
    );
    Ok(())
}
