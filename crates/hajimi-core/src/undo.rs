//! Conditional undo over trusted, durable engine observations. Incomplete intents are diagnostic only.
use crate::{fs_ops::*, ledger::*, ActionSpec, LocalizedMessage};
use std::{collections::BTreeSet, io, path::Path};
#[derive(Debug, serde::Serialize)]
pub struct UndoResult {
    pub execution_record_id: i64,
    pub status: ActionStatus,
    pub message: LocalizedMessage,
}
#[derive(Debug, Default)]
pub struct UndoReport {
    pub results: Vec<UndoResult>,
    pub uncertain: bool,
    pub cleanup_failures: Vec<CleanupFailure>,
}
#[derive(Debug)]
pub struct RecoveryItem {
    pub intent_id: i64,
    pub phase: RecordPhase,
    pub message: LocalizedMessage,
}
pub struct Undo;
impl Undo {
    /// Copy removes only the verified created target; Move/Rename restore only into an empty leaf.
    /// Overwrite/TrashExisting do not restore the disposed prior target. A claimed undo is never replayed.
    pub fn record(
        platform: &dyn FsPlatform,
        ledger: &mut Ledger,
        id: i64,
        now: i64,
        expires: i64,
        control: &mut dyn OperationControl,
    ) -> Result<UndoReport, LedgerError> {
        let mut report = UndoReport::default();
        let Some(record) = ledger.action(id)? else {
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.record_missing",
            );
            return Ok(report);
        };
        if ledger.engine_source(id)?.is_none() || record.data.phase != RecordPhase::Execution {
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.untrusted_record",
            );
            return Ok(report);
        }
        if record.data.status == ActionStatus::Started {
            report.uncertain = true;
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.recovery_required",
            );
            return Ok(report);
        }
        if !Self::recovery(ledger, record.data.run_id)?.is_empty() {
            report.uncertain = true;
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.recovery_required",
            );
            return Ok(report);
        }
        let events = ledger.run_events(record.data.run_id)?;
        if let Some(intent) = ledger.undo_claim(id)? {
            let mut done = false;
            for e in &events {
                if e.data.phase == RecordPhase::Undo
                    && e.data.status != ActionStatus::Started
                    && e.data.related_record_id == Some(intent)
                    && ledger.engine_source(e.id)?.is_some()
                {
                    done = true;
                }
            }
            report.uncertain = !done;
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                if done {
                    "undo.already_requested"
                } else {
                    "undo.recovery_required"
                },
            );
            return Ok(report);
        }
        if !matches!(
            record.data.action,
            ActionSpec::Move { .. } | ActionSpec::Rename { .. } | ActionSpec::Copy { .. }
        ) {
            push(&mut report, id, ActionStatus::Skipped, "undo.not_supported");
            return persist_skip(ledger, &record, now, report);
        }
        let e = &record.data;
        let intent = e
            .related_record_id
            .and_then(|id| events.iter().find(|r| r.id == id));
        let source_evidence = if let Some(i) = intent {
            ledger.engine_source(i.id)?.flatten()
        } else {
            None
        };
        let trusted_pair = if let Some(i) = intent {
            source_evidence.as_ref().is_some_and(complete)
                && ledger.engine_source(id)?.flatten() == source_evidence
                && i.data.status == ActionStatus::Started
                && i.data.phase == RecordPhase::Execution
                && i.data.related_record_id.is_none()
                && same_step(e, &i.data)
        } else {
            false
        };
        let evidence = e.verification.as_ref().filter(|m| complete(m));
        if !trusted_pair
            || e.status != ActionStatus::Succeeded
            || !e.committed
            || evidence.is_none()
            || e.target.is_none()
        {
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.evidence_unavailable",
            );
            return persist_skip(ledger, &record, now, report);
        }
        // A result must be uniquely paired; ambiguous execution outcomes never authorize mutation.
        if events
            .iter()
            .filter(|r| {
                r.data.phase == RecordPhase::Execution
                    && r.data.related_record_id == e.related_record_id
            })
            .count()
            != 1
        {
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.evidence_unavailable",
            );
            return persist_skip(ledger, &record, now, report);
        }
        let mut expected = evidence.ok_or_else(invalid)?.clone();
        // A later verified undo may restore this input with a new cross-volume identity.
        for restored in events.iter().rev().filter(|r| {
            r.data.phase == RecordPhase::Undo && r.data.status == ActionStatus::Succeeded
        }) {
            let Some(undo_intent) = restored
                .data
                .related_record_id
                .and_then(|id| events.iter().find(|r| r.id == id))
            else {
                continue;
            };
            let Some(execution) = undo_intent
                .data
                .related_record_id
                .and_then(|id| events.iter().find(|r| r.id == id))
            else {
                continue;
            };
            let Some(execution_intent) = execution.data.related_record_id else {
                continue;
            };
            if execution.data.source.path == e.target.as_deref().unwrap_or_default()
                && matches!(
                    execution.data.action,
                    ActionSpec::Move { .. } | ActionSpec::Rename { .. }
                )
                && ledger.engine_source(restored.id)?.is_some()
                && ledger.engine_source(execution_intent)?.flatten().as_ref() == Some(&expected)
            {
                if let Some(m) = restored.data.verification.as_ref().filter(|m| complete(m)) {
                    expected = m.clone();
                }
            }
        }
        let expected = &expected;
        let target = Path::new(e.target.as_deref().ok_or_else(invalid)?);
        let source = Path::new(&e.source.path);
        let copying = matches!(e.action, ActionSpec::Copy { .. });
        let source_parent = if copying {
            None
        } else {
            Some(source.parent().ok_or_else(invalid)?)
        };
        if expires <= now {
            return Err(invalid());
        }
        let reason = if !copying && !absent(platform, source) {
            Some("undo.source_occupied")
        } else if absent(platform, target) {
            Some("undo.target_missing")
        } else if manifest(platform, target).as_ref() != Ok(expected) {
            Some("undo.target_modified")
        } else {
            None
        };
        if let Some(reason) = reason {
            push(&mut report, id, ActionStatus::Skipped, reason);
            return persist_skip(ledger, &record, now, report);
        }
        // Bind ancestor directories against symlink/junction swaps before claiming undo_claims.
        let mut bound = std::collections::BTreeMap::new();
        let bind_paths: &[&Path] = if copying {
            &[target]
        } else {
            &[target, source]
        };
        let mut ancestors_valid = true;
        'ancestors: for path in bind_paths {
            for parent in path.ancestors().skip(1) {
                if bound.contains_key(parent) {
                    continue;
                }
                match platform.inspect(parent) {
                    Ok(meta) if meta.kind == NodeKind::Directory => {
                        bound.insert(parent.to_owned(), meta.identity);
                    }
                    _ => {
                        ancestors_valid = false;
                        break 'ancestors;
                    }
                }
            }
        }
        let ancestor_list: Vec<_> = bound.into_iter().collect();
        let _ancestor_guard = if ancestors_valid {
            platform.bind_ancestors(&ancestor_list).ok()
        } else {
            None
        };
        if _ancestor_guard.is_none() {
            push(
                &mut report,
                id,
                ActionStatus::Skipped,
                "undo.target_modified",
            );
            return persist_skip(ledger, &record, now, report);
        }
        let post_bind_reason = if !copying && !absent(platform, source) {
            Some("undo.source_occupied")
        } else if absent(platform, target) {
            Some("undo.target_missing")
        } else if manifest(platform, target).as_ref() != Ok(expected) {
            Some("undo.target_modified")
        } else {
            None
        };
        if let Some(reason) = post_bind_reason {
            push(&mut report, id, ActionStatus::Skipped, reason);
            return persist_skip(ledger, &record, now, report);
        }
        let mut undo = e.clone();
        undo.phase = RecordPhase::Undo;
        undo.status = ActionStatus::Started;
        undo.committed = false;
        undo.verification = None;
        undo.recorded_at_ms = now;
        undo.related_record_id = Some(id);
        undo.message = LocalizedMessage::new("undo.started");
        // UNIQUE claim and intent commit together before touching the OS, including across workers.
        let intent = ledger.append_engine(&undo, Some(expected), None, Some(id))?;
        let result = if copying {
            control
                .checkpoint(Checkpoint::BeforeEntryRemove, target, source)
                .map_err(|k| error(k, false))
                .and_then(|()| {
                    platform
                        .delete_verified(target, expected)
                        .map_err(|e| error(io_kind(e), false))
                })
        } else {
            let parent = source_parent.ok_or_else(invalid)?;
            let same = platform.same_volume(target, parent);
            same.map_err(|e| error(io_kind(e), false)).and_then(|same| {
                move_verified(
                    platform,
                    target,
                    source,
                    if same {
                        MoveMode::AtomicRename
                    } else {
                        MoveMode::CopyVerified
                    },
                    expected,
                    control,
                )
                .map(|_| ())
            })
        };
        undo.related_record_id = Some(intent);
        let mut failure_message = None;
        let key = match result {
            Ok(()) => {
                undo.status = ActionStatus::Succeeded;
                undo.committed = true;
                if !copying {
                    undo.verification = platform.take_publish_receipt(source);
                    if undo.verification.is_none() {
                        report.uncertain = true;
                    }
                }
                "undo.succeeded"
            }
            Err(e) => {
                undo.status = if e.kind == FsErrorKind::Cancelled {
                    ActionStatus::Cancelled
                } else {
                    ActionStatus::Failed
                };
                undo.committed = e.committed;
                failure_message = Some(e.message);
                report.cleanup_failures.extend(e.cleanup_failures);
                "undo.operation_failed"
            }
        };
        undo.message = LocalizedMessage::new(key);
        if let Some(message) = failure_message {
            undo.message.params = message.params;
        }
        if !report.cleanup_failures.is_empty() {
            undo.message.params.insert(
                "cleanup_failures".into(),
                serde_json::json!(report
                    .cleanup_failures
                    .iter()
                    .map(|f| serde_json::json!({"path":f.path,"kind":format!("{:?}",f.kind)}))
                    .collect::<Vec<_>>()),
            );
        }
        let guard = AntiRetriggerDraft {
            path: e.source.path.clone(),
            rule_id: e.rule_id.clone(),
            expires_at_ms: expires,
        };
        // Release undo_claims atomically ONLY when failure occurred strictly before OS commit,
        // allowing safe retry while preserving durable claim retention for committed/uncertain outcomes.
        let release_claim =
            if !report.uncertain && !undo.committed && undo.status != ActionStatus::Succeeded {
                Some((id, intent))
            } else {
                None
            };
        // Do not manufacture a successful durable result if guard persistence fails.
        if report.uncertain
            || ledger
                .append_engine_releasing_claim(
                    &undo,
                    None,
                    if undo.status == ActionStatus::Succeeded {
                        Some(&guard)
                    } else {
                        None
                    },
                    release_claim,
                )
                .is_err()
        {
            report.uncertain = true;
            push(
                &mut report,
                id,
                ActionStatus::Failed,
                "undo.recovery_required",
            );
        } else {
            push(&mut report, id, undo.status, key);
            if let Some(last) = report.results.last_mut() {
                last.message = undo.message;
            }
        }
        Ok(report)
    }
    /// Reverse durable append order, not wall-clock timestamps. Stop on uncertainty.
    pub fn run(
        platform: &dyn FsPlatform,
        ledger: &mut Ledger,
        run: i64,
        now: i64,
        expires: i64,
        control: &mut dyn OperationControl,
    ) -> Result<UndoReport, LedgerError> {
        let events = ledger.run_events(run)?;
        let mut report = UndoReport::default();
        if !Self::recovery(ledger, run)?.is_empty() {
            report.uncertain = true;
            return Ok(report);
        }
        for e in events.iter().filter(|e| {
            e.data.phase == RecordPhase::Execution && e.data.status != ActionStatus::Started
        }) {
            let r = Self::record(platform, ledger, e.id, now, expires, control)?;
            report.results.extend(r.results);
            report.cleanup_failures.extend(r.cleanup_failures);
            report.uncertain |= r.uncertain;
            if report.uncertain {
                break;
            }
        }
        Ok(report)
    }
    /// Close/reopen-safe diagnostics; never auto-replay or infer OS success from current paths.
    pub fn recovery(ledger: &Ledger, run: i64) -> Result<Vec<RecoveryItem>, LedgerError> {
        let events = ledger.run_events(run)?;
        let mut linked = BTreeSet::new();
        for e in &events {
            if e.data.status != ActionStatus::Started && ledger.engine_source(e.id)?.is_some() {
                if let Some(id) = e.data.related_record_id {
                    linked.insert(id);
                }
            }
        }
        let mut items = Vec::new();
        for e in &events {
            if e.data.status == ActionStatus::Started
                && ledger.engine_source(e.id)?.is_some()
                && !linked.contains(&e.id)
            {
                items.push(RecoveryItem {
                    intent_id: e.id,
                    phase: e.data.phase,
                    message: LocalizedMessage::new("undo.recovery_required"),
                });
            }
        }
        Ok(items)
    }
}
fn absent(p: &dyn FsPlatform, path: &Path) -> bool {
    matches!(p.inspect(path),Err(e) if e.kind()==io::ErrorKind::NotFound)
}
fn complete(m: &Manifest) -> bool {
    m.entries.contains_key(Path::new(""))
        && m.entries.iter().all(|(p, e)| {
            !p.is_absolute()
                && p.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                && !e.metadata.identity.is_empty()
                && match e.metadata.kind {
                    NodeKind::File => e.sha256.is_some(),
                    NodeKind::Directory => e.sha256.is_none(),
                    NodeKind::Unsupported => false,
                }
        })
}
fn same_step(a: &ActionRecordDraft, b: &ActionRecordDraft) -> bool {
    a.run_id == b.run_id
        && a.chain_index == b.chain_index
        && a.step_index == b.step_index
        && a.rule_id == b.rule_id
        && a.action == b.action
        && a.source == b.source
        && a.target == b.target
}
fn push(r: &mut UndoReport, id: i64, status: ActionStatus, key: &str) {
    r.results.push(UndoResult {
        execution_record_id: id,
        status,
        message: LocalizedMessage::new(key),
    });
}
fn invalid() -> LedgerError {
    LedgerError {
        kind: LedgerErrorKind::InvalidInput,
        message: LocalizedMessage::new("undo.invalid_request"),
    }
}
fn persist_skip(
    l: &mut Ledger,
    e: &ActionRecord,
    now: i64,
    r: UndoReport,
) -> Result<UndoReport, LedgerError> {
    let mut draft = e.data.clone();
    draft.phase = RecordPhase::Undo;
    draft.status = ActionStatus::Skipped;
    draft.committed = false;
    draft.verification = None;
    draft.related_record_id = Some(e.id);
    draft.recorded_at_ms = now;
    draft.message = r.results[0].message.clone();
    l.append_engine(&draft, None, None, None)?;
    Ok(r)
}
