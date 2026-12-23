//! Additive v2 evidence. Legacy queue rows and rows from running/partly executed
//! chains remain readable and rejectable, but cannot authorize a fresh chain.
use super::*;
use crate::{
    executor::{ExecutionEvent, ExecutionLedger},
    planner::ExecutionPlan,
    Profile,
};

pub(super) fn initialize(db: &mut Connection) -> Result<()> {
    if !installed(db)? {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !installed(&tx)? {
            tx.execute_batch("CREATE TABLE watch_receipts(path TEXT PRIMARY KEY, fingerprint TEXT NOT NULL);
              CREATE TABLE watch_intents(record_id INTEGER PRIMARY KEY REFERENCES action_records(id),path TEXT NOT NULL);
              CREATE INDEX watch_pending_path ON watch_intents(path);
              CREATE TABLE review_evidence(
                review_id INTEGER PRIMARY KEY REFERENCES review_queue(id),
                proof TEXT NOT NULL, result_run INTEGER UNIQUE REFERENCES runs(id));")?;
            // Upgrade only suppression data from durable v2 evidence. Never infer
            // authority to approve a legacy row, or replay an incomplete intent.
            let mut events=tx.prepare("SELECT a.id,a.payload,e.source_manifest FROM action_records a JOIN engine_events e ON a.id=e.record_id ORDER BY a.id")?;
            let mut rows = events.query([])?;
            while let Some(row) = rows.next()? {
                let source = row
                    .get::<_, Option<String>>(2)?
                    .as_deref()
                    .map(decode)
                    .transpose()?;
                record_receipts(
                    &tx,
                    row.get(0)?,
                    &decode(&row.get::<_, String>(1)?)?,
                    source.as_ref(),
                    None,
                    &[],
                )?;
            }
            let mut queue =
                tx.prepare("SELECT payload FROM review_queue WHERE decision IS NULL ORDER BY id")?;
            let mut rows = queue.query([])?;
            while let Some(row) = rows.next()? {
                let draft: ReviewDraft = decode(&row.get::<_, String>(0)?)?;
                guard_review(&tx, &draft.source, None)?;
            }
        }
        tx.commit()?;
    }
    ensure_anti_retrigger_path_key(db)?;
    ensure_watch_extra_intents(db)?;
    cleanup_stale_watch_intents_conn(db)?;
    db.prepare("SELECT path,fingerprint FROM watch_receipts LIMIT 0")?;
    db.prepare("SELECT record_id,path FROM watch_intents LIMIT 0")?;
    db.prepare("SELECT record_id,path FROM watch_extra_intents LIMIT 0")?;
    db.prepare("SELECT review_id,proof,result_run FROM review_evidence LIMIT 0")?;
    db.prepare("SELECT path_key FROM anti_retrigger LIMIT 0")?;
    Ok(())
}
fn ensure_watch_extra_intents(db: &mut Connection) -> Result<()> {
    let has_table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='watch_extra_intents')",
        [],
        |row| row.get(0),
    )?;
    if !has_table || !has_index(db, "watch_extra_pending_path")? {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS watch_extra_intents(\
               record_id INTEGER NOT NULL REFERENCES action_records(id),\
               path TEXT NOT NULL,\
               PRIMARY KEY(record_id, path));\
             CREATE INDEX IF NOT EXISTS watch_extra_pending_path ON watch_extra_intents(path);",
        )?;
        tx.commit()?;
    }
    Ok(())
}
fn ensure_anti_retrigger_path_key(db: &mut Connection) -> Result<()> {
    if !has_column(db, "anti_retrigger", "path_key")? || !has_index(db, "anti_retrigger_path_key")?
    {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !has_column(&tx, "anti_retrigger", "path_key")? {
            tx.execute_batch("ALTER TABLE anti_retrigger ADD COLUMN path_key TEXT;")?;
        }
        let mut missing =
            tx.prepare("SELECT record_id, path FROM anti_retrigger WHERE path_key IS NULL")?;
        let updates: Vec<(i64, String)> = missing
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(missing);
        for (record_id, path) in updates {
            let normalized = key(Path::new(&path))?;
            tx.execute(
                "UPDATE anti_retrigger SET path_key=?2 WHERE record_id=?1",
                params![record_id, normalized],
            )?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS anti_retrigger_path_key ON anti_retrigger(path_key, record_id DESC);",
        )?;
        tx.commit()?;
    }
    Ok(())
}
fn has_column(db: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}
fn has_index(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?1)",
        [name],
        |row| row.get(0),
    )?)
}
pub(super) fn cleanup_stale_watch_intents_conn(db: &mut Connection) -> Result<usize> {
    let has_any: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM watch_intents) OR EXISTS(SELECT 1 FROM watch_extra_intents)",
        [],
        |row| row.get(0),
    )?;
    if !has_any {
        return Ok(0);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let removed = tx.execute("DELETE FROM watch_intents", [])?
        + tx.execute("DELETE FROM watch_extra_intents", [])?;
    tx.commit()?;
    Ok(removed)
}
fn installed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='review_evidence')",
        [],
        |row| row.get(0),
    )?)
}
// 修改点(Step 2 目录监控根因修复): 为 watch_receipts 区分「仅待审收集回执」与「已执行防循环回执」，
// 直接平铺字段（避免 #[serde(flatten)] 经由 serde_json::Value 导致 i128 反序列化失败），
// 保持与旧版 SQLite JSON 100% 兼容（无需 Schema 升级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct StoredReceipt {
    size: u64,
    mtime_nanos: i128,
    sha256: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "is_false")]
    review_only: bool,
}

impl StoredReceipt {
    const fn from_fp(fp: ContentFingerprint, review_only: bool) -> Self {
        Self {
            size: fp.size,
            mtime_nanos: fp.mtime_nanos,
            sha256: fp.sha256,
            review_only,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn guard_review(db: &Connection, s: &SourceSnapshot, tree: Option<&Manifest>) -> Result<()> {
    if let Some(tree) = tree {
        return guard_tree_with_mode(db, &s.path, tree, true);
    }
    if !s.is_dir {
        guard(
            db,
            Path::new(&s.path),
            &ContentFingerprint {
                size: s.size,
                mtime_nanos: s.mtime_nanos,
                sha256: None,
            },
            true,
        )?;
    }
    Ok(())
}
pub(super) fn key(path: &Path) -> Result<String> {
    encode(&crate::watcher::normalize_components(path))
}
fn guard(db: &Connection, path: &Path, fp: &ContentFingerprint, review_only: bool) -> Result<()> {
    let path_key = key(path)?;
    if review_only {
        // 修改点(Step 2): 仅当已有同指纹的「已执行防循环回执」时保留不覆盖；
        // 若文件内容已更新（指纹变化），则必须刷新回执，防止重启后同一新内容重复入队。
        let existing: Option<String> = db
            .query_row(
                "SELECT fingerprint FROM watch_receipts WHERE path=?1",
                [&path_key],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(raw) = existing {
            if let Ok(prior) = decode::<StoredReceipt>(&raw) {
                let same_fp = prior.size == fp.size
                    && prior.mtime_nanos == fp.mtime_nanos
                    && (prior.sha256.is_none() || fp.sha256.is_none() || prior.sha256 == fp.sha256);
                if !prior.review_only && same_fp {
                    return Ok(());
                }
            }
        }
    }
    let receipt = StoredReceipt::from_fp(*fp, review_only);
    db.execute(
        "INSERT INTO watch_receipts(path,fingerprint) VALUES(?1,?2) ON CONFLICT(path) DO UPDATE SET fingerprint=excluded.fingerprint",
        params![path_key, encode(&receipt)?],
    )?;
    Ok(())
}
fn guard_tree_with_mode(
    db: &Connection,
    path: &str,
    tree: &Manifest,
    review_only: bool,
) -> Result<()> {
    for (relative, entry) in &tree.entries {
        if entry.metadata.kind == crate::fs_ops::NodeKind::File {
            guard(
                db,
                &Path::new(path).join(relative),
                &ContentFingerprint {
                    size: entry.metadata.size,
                    mtime_nanos: system_time_to_nanos(entry.metadata.modified),
                    sha256: entry.sha256,
                },
                review_only,
            )?;
        }
    }
    Ok(())
}
fn guard_tree(db: &Connection, path: &str, tree: &Manifest) -> Result<()> {
    guard_tree_with_mode(db, path, tree, false)
}
// Hold the destination during an unpaired intent, even if the process dies
// between publication and the result append. Never guess its content.
pub(super) fn record_receipts(
    db: &Connection,
    id: i64,
    e: &ActionRecordDraft,
    source: Option<&Manifest>,
    post_source_receipt: Option<&Manifest>,
    extra_targets: &[(String, Option<Manifest>)],
) -> Result<()> {
    let destination = match e.phase {
        RecordPhase::Undo
            if matches!(
                e.action,
                ActionSpec::Move { .. } | ActionSpec::Rename { .. }
            ) =>
        {
            Some(e.source.path.as_str())
        }
        RecordPhase::Undo | RecordPhase::Observation => None,
        RecordPhase::Execution => e.target.as_deref(),
    };
    // Only persist source receipts after commit or succeeded execution, never on Started,
    // so pre-commit Cancelled/Failed attempts do not permanently swallow unprocessed files.
    if e.status != ActionStatus::Started
        && e.phase == RecordPhase::Execution
        && (e.committed || e.status == ActionStatus::Succeeded)
    {
        if let Some(tree) = post_source_receipt.or(source) {
            guard_tree(db, &e.source.path, tree)?;
        }
    }
    if let Some(path) = destination {
        if e.status == ActionStatus::Started {
            db.execute(
                "INSERT INTO watch_intents(record_id,path) VALUES(?1,?2)",
                params![id, key(Path::new(path))?],
            )?;
        } else {
            if let Some(tree) = &e.verification {
                guard_tree(db, path, tree)?;
            }
            if let Some(intent_id) = e.related_record_id {
                db.execute("DELETE FROM watch_intents WHERE record_id=?1", [intent_id])?;
            }
        }
    }
    if e.phase == RecordPhase::Execution {
        if e.status == ActionStatus::Started {
            for (extra_path, _) in extra_targets {
                db.execute(
                    "INSERT OR IGNORE INTO watch_extra_intents(record_id,path) VALUES(?1,?2)",
                    params![id, key(Path::new(extra_path))?],
                )?;
            }
        } else {
            for (extra_path, maybe_tree) in extra_targets {
                if let Some(tree) = maybe_tree {
                    guard_tree(db, extra_path, tree)?;
                }
            }
            if let Some(intent_id) = e.related_record_id {
                db.execute(
                    "DELETE FROM watch_extra_intents WHERE record_id=?1",
                    [intent_id],
                )?;
            }
        }
    }
    Ok(())
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewAuthority {
    item: ReviewDraft,
    profile: Profile,
    source: Manifest,
    counter: Option<u64>,
}
impl ReviewAuthority {
    pub fn profile(&self) -> &Profile {
        &self.profile
    }
    pub fn draft(&self) -> &ReviewDraft {
        &self.item
    }
    pub fn counter(&self) -> Option<u64> {
        self.counter
    }
    pub fn matches(&self, plan: &ExecutionPlan) -> bool {
        plan.frozen.as_ref().is_some_and(|seal| {
            seal.profile_id == self.profile.id
                && seal.chains == plan.chains
                && seal.chains.len() == 1
                && seal.chains[0].source == self.item.source
                && seal.sources == std::slice::from_ref(&self.source)
        })
    }
}
impl Ledger {
    /// Clean up stale or orphaned `watch_intents` rows left behind by crashes or finalized runs.
    pub fn cleanup_stale_watch_intents(&mut self) -> Result<usize> {
        cleanup_stale_watch_intents_conn(&mut self.connection)
    }
    fn has_pending_watch_intent(&self, path_key: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM watch_intents WHERE path=?1) \
             OR EXISTS(SELECT 1 FROM watch_extra_intents WHERE path=?1)",
            [path_key],
            |row| row.get::<_, bool>(0),
        )?)
    }
    pub(crate) fn watch_receipt_needs_sha256(
        &self,
        path: &Path,
        size: u64,
        mtime_nanos: i128,
    ) -> Result<bool> {
        for ancestor in path.ancestors() {
            if self.has_pending_watch_intent(&key(ancestor)?)? {
                return Ok(false);
            }
        }
        let value: Option<String> = self
            .connection
            .query_row(
                "SELECT fingerprint FROM watch_receipts WHERE path=?1",
                [key(path)?],
                |r| r.get(0),
            )
            .optional()?;
        match value {
            None => Ok(false),
            Some(s) => {
                let prior: ContentFingerprint = decode(&s)?;
                Ok(
                    prior.size == size
                        && prior.mtime_nanos == mtime_nanos
                        && prior.sha256.is_some(),
                )
            }
        }
    }
    /// Returns whether `path` with content fingerprint `fp` is already suppressed by a pending
    /// execution watch intent or a durable `watch_receipts` entry.
    pub fn is_watch_suppressed(&self, path: &Path, fp: &ContentFingerprint) -> Result<bool> {
        self.already_handled(path, fp)
    }
    pub(crate) fn already_handled(&self, path: &Path, fp: &ContentFingerprint) -> Result<bool> {
        for ancestor in path.ancestors() {
            if self.has_pending_watch_intent(&key(ancestor)?)? {
                return Ok(true);
            }
        }
        let value: Option<String> = self
            .connection
            .query_row(
                "SELECT fingerprint FROM watch_receipts WHERE path=?1",
                [key(path)?],
                |r| r.get(0),
            )
            .optional()?;
        match value {
            None => Ok(false),
            Some(s) => {
                let prior: StoredReceipt = decode(&s)?;
                Ok(prior.size == fp.size
                    && prior.mtime_nanos == fp.mtime_nanos
                    && (prior.sha256.is_none() || fp.sha256.is_none() || prior.sha256 == fp.sha256))
            }
        }
    }

    /// Clears `review_only` watch receipts under `root` whose files have no pending
    /// (`decision IS NULL`) review queue entries, preserving execution receipts (anti-loop)
    /// and active pending review guards.
    // 修改点(Step 2 目录监控根因修复): 切换模式/改规则/手动扫描时解除已结待审项的永久回执屏蔽。
    pub fn clear_resolved_review_receipts(&mut self, root: &Path) -> Result<usize> {
        let root_components = crate::watcher::normalize_components(root);
        if root_components.is_empty() {
            return Ok(0);
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut pending_paths = std::collections::HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT payload FROM review_queue WHERE decision IS NULL")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let payload: String = row.get(0)?;
                if let Ok(draft) = decode::<ReviewDraft>(&payload) {
                    pending_paths.insert(crate::watcher::normalize_components(Path::new(
                        &draft.source.path,
                    )));
                }
            }
        }
        let mut to_delete = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT path, fingerprint FROM watch_receipts")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let raw_key: String = row.get(0)?;
                let raw_fp: String = row.get(1)?;
                let Ok(components) = decode::<Vec<String>>(&raw_key) else {
                    continue;
                };
                if components.len() < root_components.len()
                    || components[..root_components.len()] != root_components[..]
                {
                    continue;
                }
                let Ok(receipt) = decode::<StoredReceipt>(&raw_fp) else {
                    continue;
                };
                // 修改点(P1 待审回执前缀匹配): 待审项可能是目录，除精确路径外也保护其子树下的 review_only 回执。
                let covered_by_pending = pending_paths.iter().any(|pending| {
                    !pending.is_empty()
                        && components.len() >= pending.len()
                        && components[..pending.len()] == pending[..]
                });
                if receipt.review_only && !covered_by_pending {
                    to_delete.push(raw_key);
                }
            }
        }
        let removed = to_delete.len();
        for key in to_delete {
            tx.execute("DELETE FROM watch_receipts WHERE path=?1", [key])?;
        }
        tx.commit()?;
        Ok(removed)
    }
    pub(crate) fn queue_observed(
        &mut self,
        item: &ReviewDraft,
        profile: Option<&Profile>,
        tree: Option<Manifest>,
        counter: Option<u64>,
    ) -> Result<i64> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = insert_review(&tx, item)?;
        guard_review(&tx, &item.source, tree.as_ref())?;
        if let (Some(profile), Some(source)) = (profile, tree) {
            let proof = ReviewAuthority {
                item: item.clone(),
                profile: profile.clone(),
                source,
                counter,
            };
            tx.execute(
                "INSERT INTO review_evidence(review_id,proof) VALUES(?1,?2)",
                params![id, encode(&proof)?],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }
    pub fn review_authority(&self, id: i64) -> Result<ReviewAuthority> {
        read_authority(&self.connection, id)
    }
    pub fn review_result(&self, id: i64) -> Result<(Option<ReviewDecision>, Option<i64>)> {
        let (decision,run):(Option<String>,Option<i64>)=self.connection.query_row("SELECT q.decision,e.result_run FROM review_queue q LEFT JOIN review_evidence e ON q.id=e.review_id WHERE q.id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?)))?;
        Ok((decision.as_deref().map(decode).transpose()?, run))
    }
    pub fn review_writer<'a>(
        &'a mut self,
        id: i64,
        proof: &'a ReviewAuthority,
    ) -> impl ExecutionLedger + 'a {
        ReviewWriter {
            db: self,
            id,
            proof,
        }
    }
}
fn read_authority(db: &Connection, id: i64) -> Result<ReviewAuthority> {
    let (proof,payload,profile,run,created):(String,String,String,i64,i64)=db.query_row("SELECT e.proof,q.payload,r.profile_id,q.run_id,q.created_at_ms FROM review_queue q JOIN runs r ON q.run_id=r.id JOIN review_evidence e ON e.review_id=q.id
        WHERE q.id=?1 AND q.chain_index=0 AND q.decision IS NULL AND e.result_run IS NULL AND r.status=?2 AND r.message=?3
        AND NOT EXISTS(SELECT 1 FROM action_records WHERE run_id=r.id)",params![id,encode(&RunStatus::Completed)?,encode(&LocalizedMessage::new("watch.review_queued"))?],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?.ok_or_else(||failure(LedgerErrorKind::NotFound))?;
    let proof: ReviewAuthority = decode(&proof)?;
    if proof.profile.id != profile
        || proof.item.run_id != run
        || proof.item.chain_index != 0
        || proof.item.created_at_ms != created
        || proof.item != decode(&payload)?
    {
        return Err(failure(LedgerErrorKind::InvalidData));
    }
    Ok(proof)
}
struct ReviewWriter<'a> {
    db: &'a mut Ledger,
    id: i64,
    proof: &'a ReviewAuthority,
}
impl ExecutionLedger for ReviewWriter<'_> {
    fn start(&mut self, profile: &str, time: i64) -> Result<i64> {
        let tx = self
            .db
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if profile != self.proof.profile.id || read_authority(&tx, self.id)? != *self.proof {
            return Err(failure(LedgerErrorKind::InvalidData));
        }
        require_changed(tx.execute(
            "UPDATE review_queue SET decision=?2 WHERE id=?1 AND decision IS NULL",
            params![self.id, encode(&ReviewDecision::Approved)?],
        )?)?;
        tx.execute(
            "INSERT INTO runs(profile_id,started_at_ms,status) VALUES(?1,?2,?3)",
            params![profile, time, encode(&RunStatus::Running)?],
        )?;
        let run = tx.last_insert_rowid();
        require_changed(tx.execute(
            "UPDATE review_evidence SET result_run=?2 WHERE review_id=?1 AND result_run IS NULL",
            params![self.id, run],
        )?)?;
        tx.commit()?;
        Ok(run)
    }
    fn append(&mut self, event: &ExecutionEvent) -> Result<i64> {
        self.db.append(event)
    }
    fn finish(
        &mut self,
        id: i64,
        time: i64,
        status: RunStatus,
        message: LocalizedMessage,
    ) -> Result<()> {
        self.db.finish_run(id, time, status, message)
    }
}
