//! SQLite history and private engine provenance. Public history inserts never authorize undo.
use crate::{fs_ops::Manifest, planner::SourceSnapshot, ActionSpec, LocalizedMessage};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{path::Path, time::Duration};

mod review;
pub use review::ReviewAuthority;
pub const LEDGER_SCHEMA_VERSION: i64 = 2;
/// Per connection; callers receive Busy instead of unbounded retries.
pub const BUSY_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerErrorKind {
    Busy,
    UnsupportedSchema,
    InvalidInput,
    InvalidData,
    NotFound,
    Storage,
}
#[derive(Debug, Clone, PartialEq)]
pub struct LedgerError {
    pub kind: LedgerErrorKind,
    pub message: LocalizedMessage,
}
impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message.key)
    }
}
impl std::error::Error for LedgerError {}
fn failure(kind: LedgerErrorKind) -> LedgerError {
    let mut message = LocalizedMessage::new("ledger.operation_failed");
    message.params.insert(
        "reason".into(),
        serde_json::json!(match kind {
            LedgerErrorKind::Busy => "busy",
            LedgerErrorKind::UnsupportedSchema => "unsupported_schema",
            LedgerErrorKind::InvalidInput => "invalid_input",
            LedgerErrorKind::InvalidData => "invalid_data",
            LedgerErrorKind::NotFound => "not_found",
            LedgerErrorKind::Storage => "storage",
        }),
    );
    LedgerError { kind, message }
}
impl From<rusqlite::Error> for LedgerError {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::ErrorCode;
        failure(match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => LedgerErrorKind::Busy,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                LedgerErrorKind::InvalidData
            }
            _ => LedgerErrorKind::Storage,
        })
    }
}
type Result<T> = std::result::Result<T, LedgerError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub id: i64,
    pub profile_id: String,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub status: RunStatus,
    pub message: Option<LocalizedMessage>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Started,
    Succeeded,
    Failed,
    Skipped,
    Stale,
    Conflict,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordPhase {
    Execution,
    Undo,
    // 修改点(Step 5 历史记录补全): 记录未匹配规则、.dropitignore 忽略与预览取消等观测项；
    // 独立于 Execution/Undo，不影响撤销、崩溃恢复与待审权威证据。
    Observation,
}

// 修改点(Step 5): 历史查询按状态分组过滤（使用内置 SQLite JSON1 保持精确分页）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryStatusGroup {
    #[default]
    All,
    Executed,
    UnmatchedIgnored,
    Failed,
}
/// An append-only event for one plan step. `source` is the actual step input,
/// not necessarily the original chain source; indices refer to the frozen plan.
/// `verification` is the observed committed target manifest, not a size/mtime guess.
/// None means no verification material: consumers MUST refuse conditional undo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRecordDraft {
    pub run_id: i64,
    pub chain_index: u32,
    pub step_index: u32,
    pub rule_id: String,
    pub action: ActionSpec,
    pub source: SourceSnapshot,
    pub target: Option<String>,
    pub verification: Option<Manifest>,
    pub status: ActionStatus,
    pub phase: RecordPhase,
    /// Target may be published even when status is Failed (e.g. source removal failed).
    pub committed: bool,
    pub message: LocalizedMessage,
    pub recorded_at_ms: i64,
    /// Link to a prior event in the SAME run (e.g. intent -> outcome, execution -> undo).
    pub related_record_id: Option<i64>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ActionRecord {
    pub id: i64,
    pub data: ActionRecordDraft,
}
/// Paths/rule IDs are exact, caller-normalized identities; no OS canonicalization here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntiRetriggerDraft {
    pub path: String,
    pub rule_id: String,
    pub expires_at_ms: i64,
}
/// Observed file fingerprint used to check whether an undone file's content has changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFingerprint {
    pub size: u64,
    pub mtime_nanos: i128,
    pub sha256: Option<[u8; 32]>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewDraft {
    pub run_id: i64,
    pub chain_index: u32,
    pub source: SourceSnapshot,
    pub reason: LocalizedMessage,
    pub created_at_ms: i64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewItem {
    pub id: i64,
    pub data: ReviewDraft,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    Rejected,
}
/// Literal case-sensitive source-basename substring, exact rule/run, time [from,to).
/// Newest (recorded_at_ms,id) first; OFFSET pages are stable only without new inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuery {
    pub filename_contains: Option<String>,
    pub rule_id: Option<String>,
    pub run_id: Option<i64>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub limit: u32,
    pub offset: u64,
}
impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            filename_contains: None,
            rule_id: None,
            run_id: None,
            from_ms: None,
            to_ms: None,
            limit: 50,
            offset: 0,
        }
    }
}
// 修改点(历史页移植): 桌面历史页专用查询参数与返回结构，不影响 Ledger::history / history_filtered 原有行为。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayHistoryQuery {
    pub base: HistoryQuery,
    pub status_group: HistoryStatusGroup,
    /// 字面量关键字搜索（ASCII 忽略大小写，匹配文件名、规则 ID、源路径、目标路径）。
    pub text_contains: Option<String>,
    /// 是否按同 run 的 related_record_id 精确收拢已配对的 Started 意图记录。
    pub collapse_started: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayHistoryRecord {
    pub record: ActionRecord,
    /// 已配对 Started 意图的 recorded_at_ms；未配对或本身为 Started 意图时为 None。
    pub started_at_ms: Option<i64>,
}
/// One synchronous connection per worker. Never share a transaction across filesystem I/O.
pub struct Ledger {
    connection: Connection,
}
impl Ledger {
    /// Open a trusted local application-data path (parent must already exist).
    /// Reject unknown versions before persistent PRAGMAs; never erase/rebuild history.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        let preflight = connection.transaction()?;
        let version = schema_version(&preflight)?;
        check_version(version)?;
        if version == 0 {
            check_empty(&preflight)?;
        }
        preflight.commit()?;
        let mode = enable_wal(&connection)?;
        if mode != "wal" {
            return Err(failure(LedgerErrorKind::Storage));
        }
        connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        // 修改点(修复 CI 并发建库 SQLITE_BUSY): 经过 enable_wal 后先只读复查 user_version，
        // 若另一并发打开者已完成迁移则直接跳过 IMMEDIATE 写锁，避免与高频写入争抢写锁超时。
        if version < LEDGER_SCHEMA_VERSION && schema_version(&connection)? < LEDGER_SCHEMA_VERSION {
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Another opener may have migrated while this connection waited for the writer.
            let current = schema_version(&transaction)?;
            check_version(current)?;
            if current == 0 {
                check_empty(&transaction)?;
                transaction.execute_batch(SCHEMA_V1)?;
            }
            if current < 2 {
                // Validate v1 before migration; never repair an incomplete legacy database.
                transaction.prepare(SCHEMA_PREFLIGHT_V1)?;
                transaction.execute_batch(SCHEMA_V2)?;
                transaction.pragma_update(None, "user_version", LEDGER_SCHEMA_VERSION)?;
            }
            // 修改点(修复 CI 并发建库 SQLITE_BUSY): 在同一次 IMMEDIATE 迁移事务中一次性创建 review 扩展表与索引，
            // 避免多并发打开者各自触发 4 轮独立写锁提交导致慢盘下超过 BUSY_TIMEOUT。
            review::ensure_in_tx(&transaction)?;
            transaction.commit()?;
        }
        // Fail closed on incomplete schema; do not silently CREATE IF NOT EXISTS.
        connection.prepare(SCHEMA_PREFLIGHT_V1)?;
        connection.prepare("SELECT e.record_id,e.source_manifest,c.execution_id,c.intent_id FROM engine_events e,undo_claims c LIMIT 0")?;
        review::initialize(&mut connection)?;
        Ok(Self { connection })
    }
    pub fn start_run(&mut self, profile_id: &str, started_at_ms: i64) -> Result<i64> {
        nonempty(profile_id)?;
        self.connection.execute(
            "INSERT INTO runs(profile_id,started_at_ms,status) VALUES(?1,?2,?3)",
            params![profile_id, started_at_ms, encode(&RunStatus::Running)?],
        )?;
        Ok(self.connection.last_insert_rowid())
    }
    /// Terminal summary only; late recovery events can still be appended to this run.
    pub fn finish_run(
        &mut self,
        id: i64,
        time: i64,
        status: RunStatus,
        message: LocalizedMessage,
    ) -> Result<()> {
        if status == RunStatus::Running {
            return Err(failure(LedgerErrorKind::InvalidInput));
        }
        nonempty(&message.key)?;
        // Never reject finish_run on NTP wall-clock rollback; clamp monotonically to started_at_ms.
        let changed = self.connection.execute(
            "UPDATE runs SET finished_at_ms=MAX(started_at_ms,?2),status=?3,message=?4 WHERE id=?1 AND status=?5",
            params![
                id,
                time,
                encode(&status)?,
                encode(&message)?,
                encode(&RunStatus::Running)?
            ],
        )?;
        require_changed(changed)
    }
    pub fn run(&self, id: i64) -> Result<Option<Run>> {
        let row = self.connection.query_row("SELECT profile_id,started_at_ms,finished_at_ms,status,message FROM runs WHERE id=?1", [id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
        }).optional()?;
        row.map(
            |(profile_id, started_at_ms, finished_at_ms, status, message)| {
                Ok(Run {
                    id,
                    profile_id,
                    started_at_ms,
                    finished_at_ms,
                    status: decode(&status)?,
                    message: message.map(|v| decode(&v)).transpose()?,
                })
            },
        )
        .transpose()
    }
    /// Commit event + optional suppression atomically. No REPLACE/UPDATE/delete history.
    /// Persist Started before OS work, then append its outcome linked by related_record_id.
    /// A crash between OS commit and this call is NOT an automatic retry authorization.
    pub fn record_action(
        &mut self,
        record: &ActionRecordDraft,
        guard: Option<&AntiRetriggerDraft>,
    ) -> Result<i64> {
        self.append_internal(record, guard, None, None, &[], None, None)
    }
    pub(crate) fn append_engine(
        &mut self,
        record: &ActionRecordDraft,
        source: Option<&Manifest>,
        guard: Option<&AntiRetriggerDraft>,
        claim: Option<i64>,
    ) -> Result<i64> {
        self.append_internal(record, guard, Some(source), None, &[], claim, None)
    }
    pub(crate) fn append_engine_event(
        &mut self,
        record: &ActionRecordDraft,
        source: Option<&Manifest>,
        post_source_receipt: Option<&Manifest>,
        extra_targets: &[(String, Option<Manifest>)],
    ) -> Result<i64> {
        self.append_internal(
            record,
            None,
            Some(source),
            post_source_receipt,
            extra_targets,
            None,
            None,
        )
    }
    pub(crate) fn append_engine_releasing_claim(
        &mut self,
        record: &ActionRecordDraft,
        source: Option<&Manifest>,
        guard: Option<&AntiRetriggerDraft>,
        release_claim: Option<(i64, i64)>,
    ) -> Result<i64> {
        self.append_internal(record, guard, Some(source), None, &[], None, release_claim)
    }
    #[allow(clippy::too_many_arguments)]
    fn append_internal(
        &mut self,
        record: &ActionRecordDraft,
        guard: Option<&AntiRetriggerDraft>,
        engine_source: Option<Option<&Manifest>>,
        post_source_receipt: Option<&Manifest>,
        extra_targets: &[(String, Option<Manifest>)],
        claim: Option<i64>,
        release_claim: Option<(i64, i64)>,
    ) -> Result<i64> {
        nonempty(&record.source.path)?;
        nonempty(&record.rule_id)?;
        nonempty(&record.message.key)?;
        if let Some(target) = &record.target {
            nonempty(target)?;
        }
        for (extra_path, _) in extra_targets {
            nonempty(extra_path)?;
        }
        let payload = encode(record)?;
        let filename = record
            .source
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or_default();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute("INSERT INTO action_records(run_id,filename,rule_id,recorded_at_ms,related_record_id,payload) VALUES(?1,?2,?3,?4,?5,?6)",
            params![record.run_id, filename, record.rule_id, record.recorded_at_ms, record.related_record_id, payload])?;
        let id = transaction.last_insert_rowid();
        if let Some(source) = engine_source {
            review::record_receipts(
                &transaction,
                id,
                record,
                source,
                post_source_receipt,
                extra_targets,
            )?;
            transaction.execute(
                "INSERT INTO engine_events(record_id,source_manifest) VALUES(?1,?2)",
                params![id, source.map(encode).transpose()?],
            )?;
        }
        if let Some(execution) = claim {
            transaction.execute(
                "INSERT INTO undo_claims(execution_id,intent_id) VALUES(?1,?2)",
                params![execution, id],
            )?;
        }
        if let Some((execution, intent)) = release_claim {
            transaction.execute(
                "DELETE FROM undo_claims WHERE execution_id=?1 AND intent_id=?2",
                params![execution, intent],
            )?;
        }
        if let Some(guard) = guard {
            nonempty(&guard.path)?;
            nonempty(&guard.rule_id)?;
            let path_key = review::key(Path::new(&guard.path))?;
            transaction.execute(
                "INSERT INTO anti_retrigger(record_id,path,path_key,rule_id,created_at_ms,expires_at_ms) VALUES(?1,?2,?3,?4,?5,?6)",
                params![
                    id,
                    guard.path,
                    path_key,
                    guard.rule_id,
                    record.recorded_at_ms,
                    guard.expires_at_ms
                ],
            )?;
        }
        transaction.commit()?;
        Ok(id)
    }
    pub(crate) fn engine_source(&self, id: i64) -> Result<Option<Option<Manifest>>> {
        let row: Option<Option<String>> = self
            .connection
            .query_row(
                "SELECT source_manifest FROM engine_events WHERE record_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        row.map(|s| s.map(|v| decode(&v)).transpose()).transpose()
    }
    pub fn undo_requested(&self, id: i64) -> Result<bool> {
        Ok(self.undo_claim(id)?.is_some())
    }
    pub(crate) fn undo_claim(&self, id: i64) -> Result<Option<i64>> {
        Ok(self
            .connection
            .query_row(
                "SELECT intent_id FROM undo_claims WHERE execution_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }
    /// Stable append order, not wall-clock order. Used only for bounded run recovery/undo.
    pub(crate) fn run_events(&self, run: i64) -> Result<Vec<ActionRecord>> {
        let mut statement = self
            .connection
            .prepare("SELECT id,payload FROM action_records WHERE run_id=?1 ORDER BY id DESC")?;
        let rows =
            statement.query_map([run], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.map(|r| {
            let (id, payload) = r?;
            Ok(ActionRecord {
                id,
                data: decode(&payload)?,
            })
        })
        .collect()
    }
    pub fn action(&self, id: i64) -> Result<Option<ActionRecord>> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM action_records WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        payload
            .map(|payload| {
                Ok(ActionRecord {
                    id,
                    data: decode(&payload)?,
                })
            })
            .transpose()
    }
    pub fn history(&self, query: &HistoryQuery) -> Result<Vec<ActionRecord>> {
        self.history_filtered(query, HistoryStatusGroup::All)
    }

    // 修改点(Step 5): 支持按状态分组（全部 / 已执行 / 未匹配与忽略 / 失败）在 SQLite 层精确分页过滤。
    pub fn history_filtered(
        &self,
        query: &HistoryQuery,
        status_group: HistoryStatusGroup,
    ) -> Result<Vec<ActionRecord>> {
        let offset = page(query.limit, query.offset)?;
        if matches!((query.from_ms, query.to_ms), (Some(from), Some(to)) if from > to) {
            return Err(failure(LedgerErrorKind::InvalidInput));
        }
        let status_clause = status_group_sql(status_group, false);
        let sql = format!(
            "SELECT id,payload FROM action_records \
             WHERE (?1 IS NULL OR instr(filename,?1)>0) \
               AND (?2 IS NULL OR rule_id=?2) \
               AND (?3 IS NULL OR recorded_at_ms>=?3) \
               AND (?4 IS NULL OR recorded_at_ms<?4) \
               AND (?5 IS NULL OR run_id=?5){status_clause} \
             ORDER BY recorded_at_ms DESC,id DESC LIMIT ?6 OFFSET ?7"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(
            params![
                query.filename_contains,
                query.rule_id,
                query.from_ms,
                query.to_ms,
                query.run_id,
                query.limit,
                offset
            ],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?;
        rows.map(|row| {
            let (id, payload) = row?;
            Ok(ActionRecord {
                id,
                data: decode(&payload)?,
            })
        })
        .collect()
    }

    // 修改点(历史页移植): 历史视图专用查询；仅通过同 run 的外键 related_record_id 与同 phase
    // 明确配对结果收拢已配对的 Started 执行前意图，未配对意图保留提示核验，绝不按路径或时间猜测。
    pub fn history_display(
        &self,
        query: &DisplayHistoryQuery,
    ) -> Result<Vec<DisplayHistoryRecord>> {
        let offset = page(query.base.limit, query.base.offset)?;
        if matches!((query.base.from_ms, query.base.to_ms), (Some(from), Some(to)) if from > to) {
            return Err(failure(LedgerErrorKind::InvalidInput));
        }
        let status_clause = status_group_sql(query.status_group, true);
        let collapse_clause = if query.collapse_started {
            " AND NOT (\
                json_extract(a.payload, '$.status') = 'started' \
                AND EXISTS (\
                    SELECT 1 FROM action_records o \
                    WHERE o.run_id = a.run_id \
                      AND o.related_record_id = a.id \
                      AND json_extract(o.payload, '$.phase') = json_extract(a.payload, '$.phase') \
                      AND json_extract(o.payload, '$.status') != 'started'\
                )\
            )"
        } else {
            ""
        };
        let text_filter = query
            .text_contains
            .as_deref()
            .filter(|value| !value.is_empty());
        let sql = format!(
            "SELECT \
               a.id, \
               a.payload, \
               CASE \
                 WHEN json_extract(a.payload, '$.status') != 'started' \
                  AND i.id IS NOT NULL \
                  AND json_extract(i.payload, '$.status') = 'started' \
                  AND json_extract(i.payload, '$.phase') = json_extract(a.payload, '$.phase') \
                 THEN i.recorded_at_ms \
                 ELSE NULL \
               END AS started_at_ms \
             FROM action_records a \
             LEFT JOIN action_records i \
               ON i.id = a.related_record_id AND i.run_id = a.run_id \
             WHERE (?1 IS NULL OR instr(a.filename,?1)>0) \
               AND (?2 IS NULL OR a.rule_id=?2) \
               AND (?3 IS NULL OR a.recorded_at_ms>=?3) \
               AND (?4 IS NULL OR a.recorded_at_ms<?4) \
               AND (?5 IS NULL OR a.run_id=?5) \
               AND (?8 IS NULL \
                 OR instr(lower(a.filename), lower(?8)) > 0 \
                 OR instr(lower(a.rule_id), lower(?8)) > 0 \
                 OR instr(lower(COALESCE(json_extract(a.payload, '$.source.path'), '')), lower(?8)) > 0 \
                 OR instr(lower(COALESCE(json_extract(a.payload, '$.target'), '')), lower(?8)) > 0)\
               {status_clause}{collapse_clause} \
             ORDER BY a.recorded_at_ms DESC, a.id DESC LIMIT ?6 OFFSET ?7"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(
            params![
                query.base.filename_contains,
                query.base.rule_id,
                query.base.from_ms,
                query.base.to_ms,
                query.base.run_id,
                query.base.limit,
                offset,
                text_filter
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                ))
            },
        )?;
        rows.map(|row| {
            let (id, payload, started_at_ms) = row?;
            Ok(DisplayHistoryRecord {
                record: ActionRecord {
                    id,
                    data: decode(&payload)?,
                },
                started_at_ms,
            })
        })
        .collect()
    }

    /// Returns the latest `action_records.id` (0 when empty) for lightweight change detection.
    // 修改点(Step 5): 供桌面主机检测新写入的历史/观测记录并广播历史页实时刷新。
    pub fn latest_record_id(&self) -> Result<i64> {
        Ok(self.connection.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM action_records",
            [],
            |r| r.get(0),
        )?)
    }

    /// Returns whether an identical observation (`rule_id`, `path`, `size`, `mtime_nanos`)
    /// has already been persisted, preventing duplicate `.dropitignore` rows across restarts.
    // 修改点(Step 5 + P1 去重完整性): 去除 LIMIT 8 截断并用归一化路径组件比对，避免同名文件超 8 个或分隔符/大小写差异导致重复写入。
    pub fn has_observation(&self, rule_id: &str, source: &SourceSnapshot) -> Result<bool> {
        let filename = source.path.rsplit(['/', '\\']).next().unwrap_or_default();
        let target_components = crate::watcher::normalize_components(Path::new(&source.path));
        let mut stmt = self.connection.prepare(
            "SELECT payload FROM action_records WHERE rule_id=?1 AND filename=?2 AND json_extract(payload, '$.phase')='observation' ORDER BY id DESC",
        )?;
        let rows = stmt.query_map(params![rule_id, filename], |r| r.get::<_, String>(0))?;
        for row in rows {
            if let Ok(record) = decode::<ActionRecordDraft>(&row?) {
                if record.phase == RecordPhase::Observation
                    && record.source.size == source.size
                    && record.source.mtime_nanos == source.mtime_nanos
                    && crate::watcher::normalize_components(Path::new(&record.source.path))
                        == target_components
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Records non-mutating observation entries (unmatched files, `.dropitignore`-ignored files,
    /// or rejected preview items) in an isolated completed run without writing `engine_events`
    /// or `watch_receipts`, keeping Undo, crash recovery, and ReviewAuthority completely untouched.
    // 修改点(Step 5 + P1 事务原子性): 单事务原子写入 Completed run 与全部观测条目，避免中途失败残留 Running 孤立 run。
    pub fn record_observations(
        &mut self,
        profile_id: &str,
        now_ms: i64,
        items: &[(SourceSnapshot, &str, LocalizedMessage)],
    ) -> Result<Option<i64>> {
        if items.is_empty() {
            return Ok(None);
        }
        nonempty(profile_id)?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let completed_status = encode(&RunStatus::Completed)?;
        let run_message = encode(&LocalizedMessage::new("history.observation_recorded"))?;
        tx.execute(
            "INSERT INTO runs(profile_id,started_at_ms,finished_at_ms,status,message) VALUES(?1,?2,?2,?3,?4)",
            params![profile_id, now_ms, completed_status, run_message],
        )?;
        let run_id = tx.last_insert_rowid();
        for (idx, (source, rule_id, message)) in items.iter().enumerate() {
            nonempty(&source.path)?;
            nonempty(rule_id)?;
            nonempty(&message.key)?;
            let draft = ActionRecordDraft {
                run_id,
                chain_index: idx as u32,
                step_index: 0,
                rule_id: (*rule_id).to_owned(),
                action: ActionSpec::Ignore {
                    on_error: crate::model::OnError::Skip,
                },
                source: source.clone(),
                target: None,
                verification: None,
                status: ActionStatus::Skipped,
                phase: RecordPhase::Observation,
                committed: false,
                message: message.clone(),
                recorded_at_ms: now_ms,
                related_record_id: None,
            };
            let payload = encode(&draft)?;
            let filename = draft
                .source
                .path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO action_records(run_id,filename,rule_id,recorded_at_ms,related_record_id,payload) VALUES(?1,?2,?3,?4,?5,?6)",
                params![run_id, filename, draft.rule_id, draft.recorded_at_ms, draft.related_record_id, payload],
            )?;
        }
        tx.commit()?;
        Ok(Some(run_id))
    }
    pub fn is_suppressed(&self, path: &str, rule_id: &str, now_ms: i64) -> Result<bool> {
        Ok(self.connection.query_row("SELECT EXISTS(SELECT 1 FROM anti_retrigger WHERE path=?1 AND rule_id=?2 AND created_at_ms<=?3 AND expires_at_ms>?3)", params![path, rule_id, now_ms], |r| r.get(0))?)
    }
    /// Returns `true` if `path` (or an undone ancestor directory) has a recorded
    /// anti-retrigger guard whose file fingerprint (`size`, `mtime_nanos`, and `sha256`
    /// when available) still matches `fingerprint`.
    /// Unlike `is_suppressed` (which enforces TTL expiry), S3 content+mtime protection
    /// remains active across TTL expiry and ledger reopens while the undone file itself
    /// is untouched, while allowing re-downloaded files with a new `mtime_nanos` to trigger.
    pub fn is_anti_retrigger_protected(
        &self,
        path: &Path,
        fingerprint: &ContentFingerprint,
    ) -> Result<bool> {
        self.check_anti_retrigger_protected(path, fingerprint, None)
    }
    /// Indexed anti-retrigger check bounded by the guard's `[created_at_ms, expires_at_ms)` window.
    pub fn is_anti_retrigger_protected_at(
        &self,
        path: &Path,
        fingerprint: &ContentFingerprint,
        now_ms: i64,
    ) -> Result<bool> {
        self.check_anti_retrigger_protected(path, fingerprint, Some(now_ms))
    }
    pub(crate) fn needs_watch_sha256(
        &self,
        path: &Path,
        size: u64,
        mtime_nanos: i128,
    ) -> Result<bool> {
        if self.watch_receipt_needs_sha256(path, size, mtime_nanos)? {
            return Ok(true);
        }
        for ancestor in path.ancestors() {
            let Ok(rel) = path.strip_prefix(ancestor) else {
                continue;
            };
            if let Some((_, Some(entry))) = self.latest_anti_retrigger_entry(ancestor, rel, None)? {
                if entry.metadata.size == size
                    && system_time_to_nanos(entry.metadata.modified) == mtime_nanos
                    && entry.sha256.is_some()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn check_anti_retrigger_protected(
        &self,
        path: &Path,
        fingerprint: &ContentFingerprint,
        now_ms: Option<i64>,
    ) -> Result<bool> {
        if let Some((record, entry)) =
            self.latest_anti_retrigger_entry(path, Path::new(""), now_ms)?
        {
            if let Some(root_entry) = entry {
                return Ok(anti_retrigger_entry_matches(&root_entry, fingerprint));
            }
            return Ok(record.source.size == fingerprint.size
                && record.source.mtime_nanos == fingerprint.mtime_nanos);
        }
        for ancestor in path.ancestors().skip(1) {
            let Ok(rel) = path.strip_prefix(ancestor) else {
                continue;
            };
            if rel.as_os_str().is_empty() {
                continue;
            }
            if let Some((_, Some(child_entry))) =
                self.latest_anti_retrigger_entry(ancestor, rel, now_ms)?
            {
                return Ok(anti_retrigger_entry_matches(&child_entry, fingerprint));
            }
        }
        Ok(false)
    }
    fn latest_anti_retrigger_entry(
        &self,
        guard_path: &Path,
        rel: &Path,
        now_ms: Option<i64>,
    ) -> Result<Option<(ActionRecordDraft, Option<crate::fs_ops::Entry>)>> {
        let path_key = review::key(guard_path)?;
        let payload: Option<String> = match now_ms {
            None => self
                .connection
                .query_row(
                    "SELECT a.payload \
                     FROM anti_retrigger g \
                     JOIN action_records a ON a.id = g.record_id \
                     WHERE g.path_key = ?1 \
                     ORDER BY g.record_id DESC \
                     LIMIT 1",
                    [path_key],
                    |r| r.get(0),
                )
                .optional()?,
            Some(now) => self
                .connection
                .query_row(
                    "SELECT a.payload \
                     FROM anti_retrigger g \
                     JOIN action_records a ON a.id = g.record_id \
                     WHERE g.path_key = ?1 AND g.created_at_ms <= ?2 AND g.expires_at_ms > ?2 \
                     ORDER BY g.record_id DESC \
                     LIMIT 1",
                    params![path_key, now],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let Some(payload) = payload else {
            return Ok(None);
        };
        let record: ActionRecordDraft = decode(&payload)?;
        let entry = record
            .verification
            .as_ref()
            .and_then(|manifest| manifest.entries.get(rel).cloned());
        let entry = if entry.is_some() {
            entry
        } else if record.phase == RecordPhase::Undo {
            if let Some(intent_id) = record.related_record_id {
                self.engine_source(intent_id)?
                    .flatten()
                    .and_then(|manifest| manifest.entries.get(rel).cloned())
            } else {
                None
            }
        } else {
            None
        };
        Ok(Some((record, entry)))
    }
    pub fn enqueue_review(&mut self, item: &ReviewDraft) -> Result<i64> {
        insert_review(&self.connection, item)
    }
    pub fn pending_review_count(&self) -> Result<u64> {
        Ok(self.connection.query_row(
            "SELECT count(*) FROM review_queue WHERE decision IS NULL",
            [],
            |row| row.get::<_, i64>(0).map(|n| n as u64),
        )?)
    }
    /// FIFO pending queue, bounded just like history. Decisions retain rows for audit.
    pub fn pending_reviews(&self, limit: u32, offset: u64) -> Result<Vec<ReviewItem>> {
        let offset = page(limit, offset)?;
        let mut statement = self.connection.prepare("SELECT id,payload FROM review_queue WHERE decision IS NULL ORDER BY created_at_ms,id LIMIT ?1 OFFSET ?2")?;
        let rows = statement.query_map(params![limit, offset], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (id, payload) = row?;
            Ok(ReviewItem {
                id,
                data: decode(&payload)?,
            })
        })
        .collect()
    }
    pub fn resolve_review(&mut self, id: i64, decision: ReviewDecision) -> Result<()> {
        require_changed(self.connection.execute(
            "UPDATE review_queue SET decision=?2 WHERE id=?1 AND decision IS NULL",
            params![id, encode(&decision)?],
        )?)
    }
}
fn anti_retrigger_entry_matches(
    entry: &crate::fs_ops::Entry,
    fingerprint: &ContentFingerprint,
) -> bool {
    entry.metadata.size == fingerprint.size
        && system_time_to_nanos(entry.metadata.modified) == fingerprint.mtime_nanos
        && match (entry.sha256, fingerprint.sha256) {
            (Some(expected), Some(actual)) => expected == actual,
            _ => true,
        }
}
// Journal-mode conversion can return BUSY without invoking SQLite's busy handler.
// Bound only this initialization retry; normal writes use busy_timeout directly.
// 修改点(修复 CI 并发建库 SQLITE_BUSY): 先只读查询当前 journal_mode，若已为 wal 直接返回，避免对已就绪 WAL 库重复抢写锁。
fn enable_wal(connection: &Connection) -> Result<String> {
    if let Ok(current) =
        connection.query_row::<String, _, _>("PRAGMA journal_mode", [], |r| r.get(0))
    {
        if current.eq_ignore_ascii_case("wal") {
            return Ok(current.to_ascii_lowercase());
        }
    }
    let deadline = std::time::Instant::now() + BUSY_TIMEOUT;
    loop {
        match connection.query_row::<String, _, _>("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        {
            Ok(mode) => return Ok(mode.to_ascii_lowercase()),
            Err(error) => {
                if let Ok(current) =
                    connection.query_row::<String, _, _>("PRAGMA journal_mode", [], |r| r.get(0))
                {
                    if current.eq_ignore_ascii_case("wal") {
                        return Ok(current.to_ascii_lowercase());
                    }
                }
                let error = LedgerError::from(error);
                if error.kind != LedgerErrorKind::Busy || std::time::Instant::now() >= deadline {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
fn nonempty(value: &str) -> Result<()> {
    if value.is_empty() || value.contains('\0') {
        Err(failure(LedgerErrorKind::InvalidInput))
    } else {
        Ok(())
    }
}
fn system_time_to_nanos(time: std::time::SystemTime) -> i128 {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(err) => -(err.duration().as_nanos() as i128),
    }
}
// 修改点(历史页移植): 统一状态分组 SQL 片段，供原始历史与折叠视图查询共享。
fn status_group_sql(status_group: HistoryStatusGroup, aliased: bool) -> &'static str {
    match (status_group, aliased) {
        (HistoryStatusGroup::All, _) => "",
        (HistoryStatusGroup::Executed, false) => {
            " AND json_extract(payload, '$.phase') != 'observation' \
              AND json_extract(payload, '$.status') IN ('succeeded', 'started')"
        }
        (HistoryStatusGroup::Executed, true) => {
            " AND json_extract(a.payload, '$.phase') != 'observation' \
              AND json_extract(a.payload, '$.status') IN ('succeeded', 'started')"
        }
        (HistoryStatusGroup::UnmatchedIgnored, false) => {
            " AND (json_extract(payload, '$.phase') = 'observation' \
              OR json_extract(payload, '$.status') = 'skipped')"
        }
        (HistoryStatusGroup::UnmatchedIgnored, true) => {
            " AND (json_extract(a.payload, '$.phase') = 'observation' \
              OR json_extract(a.payload, '$.status') = 'skipped')"
        }
        (HistoryStatusGroup::Failed, false) => {
            " AND json_extract(payload, '$.status') IN ('failed', 'conflict', 'stale', 'cancelled')"
        }
        (HistoryStatusGroup::Failed, true) => {
            " AND json_extract(a.payload, '$.status') IN ('failed', 'conflict', 'stale', 'cancelled')"
        }
    }
}
fn page(limit: u32, offset: u64) -> Result<i64> {
    if !(1..=500).contains(&limit) {
        return Err(failure(LedgerErrorKind::InvalidInput));
    }
    offset
        .try_into()
        .map_err(|_| failure(LedgerErrorKind::InvalidInput))
}
fn require_changed(count: usize) -> Result<()> {
    if count == 1 {
        Ok(())
    } else {
        Err(failure(LedgerErrorKind::NotFound))
    }
}
fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| failure(LedgerErrorKind::InvalidInput))
}
fn decode<T: DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|_| failure(LedgerErrorKind::InvalidData))
}
fn schema_version(connection: &Connection) -> Result<i64> {
    Ok(connection.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}
fn check_version(version: i64) -> Result<()> {
    if !(0..=LEDGER_SCHEMA_VERSION).contains(&version) {
        let mut message = LocalizedMessage::new("ledger.schema_unsupported");
        message.params.insert("actual".into(), version.into());
        message
            .params
            .insert("expected".into(), LEDGER_SCHEMA_VERSION.into());
        Err(LedgerError {
            kind: LedgerErrorKind::UnsupportedSchema,
            message,
        })
    } else {
        Ok(())
    }
}
fn check_empty(connection: &Connection) -> Result<()> {
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
        [],
        |r| r.get(0),
    )?;
    if count != 0 {
        Err(failure(LedgerErrorKind::InvalidData))
    } else {
        Ok(())
    }
}
const SCHEMA_PREFLIGHT_V1: &str = "SELECT r.id,r.profile_id,r.started_at_ms,r.finished_at_ms,r.status,r.message,a.id,a.run_id,a.filename,a.rule_id,a.recorded_at_ms,a.related_record_id,a.payload,g.record_id,g.path,g.rule_id,g.created_at_ms,g.expires_at_ms,q.id,q.run_id,q.chain_index,q.created_at_ms,q.payload,q.decision FROM runs r, action_records a, anti_retrigger g, review_queue q LIMIT 0";
const SCHEMA_V1: &str = "
CREATE TABLE runs (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 profile_id TEXT NOT NULL,
 started_at_ms INTEGER NOT NULL,
 finished_at_ms INTEGER,
 status TEXT NOT NULL,
 message TEXT
);
CREATE TABLE action_records (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 run_id INTEGER NOT NULL REFERENCES runs(id),
 filename TEXT NOT NULL,
 rule_id TEXT NOT NULL,
 recorded_at_ms INTEGER NOT NULL,
 related_record_id INTEGER CHECK(related_record_id<id),
 payload TEXT NOT NULL,
 UNIQUE(id,run_id),
 FOREIGN KEY(related_record_id,run_id) REFERENCES action_records(id,run_id)
);
CREATE INDEX history_time ON action_records(recorded_at_ms DESC,id DESC);
CREATE INDEX history_rule ON action_records(rule_id,recorded_at_ms DESC,id DESC);
CREATE INDEX history_run ON action_records(run_id,recorded_at_ms DESC,id DESC);
CREATE TABLE anti_retrigger (
 record_id INTEGER PRIMARY KEY REFERENCES action_records(id),
 path TEXT NOT NULL,
 rule_id TEXT NOT NULL,
 created_at_ms INTEGER NOT NULL,
 expires_at_ms INTEGER NOT NULL CHECK(expires_at_ms>created_at_ms)
);
CREATE INDEX suppression_lookup ON anti_retrigger(path,rule_id,expires_at_ms);
CREATE TABLE review_queue (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 run_id INTEGER NOT NULL REFERENCES runs(id),
 chain_index INTEGER NOT NULL,
 created_at_ms INTEGER NOT NULL,
 payload TEXT NOT NULL,
 decision TEXT,
 UNIQUE(run_id,chain_index)
);
CREATE INDEX pending_review ON review_queue(decision,created_at_ms,id);
";

const SCHEMA_V2: &str = "
CREATE TABLE engine_events (
 record_id INTEGER PRIMARY KEY REFERENCES action_records(id),
 source_manifest TEXT
);
CREATE TABLE undo_claims (
 execution_id INTEGER PRIMARY KEY REFERENCES action_records(id),
 intent_id INTEGER NOT NULL UNIQUE REFERENCES action_records(id)
);
";

fn insert_review(db: &Connection, item: &ReviewDraft) -> Result<i64> {
    nonempty(&item.source.path)?;
    nonempty(&item.reason.key)?;
    db.execute(
        "INSERT INTO review_queue(run_id,chain_index,created_at_ms,payload) VALUES(?1,?2,?3,?4)",
        params![
            item.run_id,
            item.chain_index,
            item.created_at_ms,
            encode(item)?
        ],
    )?;
    Ok(db.last_insert_rowid())
}
