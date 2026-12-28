//! Shared SQLite-backed storage for HITL `ask` state, the message/thread ->
//! Orca chat mapping (`store/thread_chat.rs`), the channels open for plain
//! answers (`store/channel_listen.rs`), the messages owed to Orca
//! (`store/delivery.rs`), the answers of asks (`store/ask_answer.rs`), what was
//! missed (`store/missed.rs`) and the drops already logged
//! (`store/logged_drop.rs`). Both the CLI's `ask`
//! command (`commands/ask.rs`) and the daemon's interaction handler
//! (`daemon/interactions.rs`) open the same `~/.areum/discord/discord.db`
//! file through this module — it owns the schema and the conditional updates
//! that resolve concurrent responses.
//! Connection is not `Sync`; the daemon holds a single `AskStore` on one task
//! across `.await` points rather than sharing it across tasks (see
//! `daemon/gateway.rs::run`), so no spawn_blocking/locking wrapper is needed.

use std::path::Path;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::common::error::{AppError, ErrorKind};

/// Lifecycle status of an ask, mirrored 1:1 with the `asks.status` TEXT column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskStatus {
    Pending,
    Answered,
    TimedOut,
}

/// Fail-fast column decoding: an unknown status string in the DB is a schema
/// contract violation, surfaced as a conversion error rather than defaulted.
impl FromSql for AskStatus {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "pending" => Ok(AskStatus::Pending),
            "answered" => Ok(AskStatus::Answered),
            "timed_out" => Ok(AskStatus::TimedOut),
            other => Err(FromSqlError::Other(
                format!("unknown ask status in store: {other}").into(),
            )),
        }
    }
}

/// Decodes the `options` TEXT column (JSON array) straight from the row,
/// with the same fail-fast contract as [`AskStatus`]'s `FromSql`.
struct OptionsJson(Vec<String>);

impl FromSql for OptionsJson {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?)
            .map(OptionsJson)
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

/// Decodes the `allowed_users` TEXT column (JSON array of user ids), same
/// fail-fast contract as [`OptionsJson`].
struct UserIdsJson(Vec<String>);

impl FromSql for UserIdsJson {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?)
            .map(UserIdsJson)
            .map_err(|e| FromSqlError::Other(Box::new(e)))
    }
}

/// A new ask to persist. Status always starts at `pending`; the response
/// columns (`kind`/`value`/`answered_by`/`answered_at`) start NULL and are
/// filled in later by `try_answer`/`try_timeout`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct NewAsk {
    pub(crate) ask_id: String,
    pub(crate) channel_id: String,
    pub(crate) question: String,
    pub(crate) options: Vec<String>,
    pub(crate) allow_text: bool,
    /// Discord user ids allowed to answer; empty means anyone.
    pub(crate) allowed_users: Vec<String>,
    pub(crate) multi_select: bool,
    pub(crate) created_at: String,
    pub(crate) timeout_at: String,
}

/// A persisted `asks` row. Timestamps are RFC3339 strings normalized to
/// canonical UTC at the write boundary (see [`normalize_utc`]), matching the
/// rest of the crate's timestamp convention (see `output::payload`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AskRecord {
    pub(crate) ask_id: String,
    pub(crate) channel_id: String,
    pub(crate) question: String,
    pub(crate) options: Vec<String>,
    pub(crate) allow_text: bool,
    pub(crate) allowed_users: Vec<String>,
    pub(crate) multi_select: bool,
    pub(crate) status: AskStatus,
    pub(crate) kind: Option<String>,
    pub(crate) value: Option<String>,
    pub(crate) answered_by: Option<String>,
    pub(crate) created_at: String,
    pub(crate) timeout_at: String,
    pub(crate) answered_at: Option<String>,
}

/// How long any statement waits on a lock held by the other process (the CLI
/// vs. the daemon) before giving up. Also the retry budget for the WAL
/// transition in [`enable_wal`], which cannot rely on the busy handler.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(5_000);

/// Synchronous rusqlite wrapper. A single connection is not `Sync` — this
/// type is deliberately a thin owner of that connection and the SQL that
/// runs against it, nothing more (async usage patterns are a later unit's
/// concern).
pub(crate) struct AskStore {
    conn: Connection,
}

impl AskStore {
    /// Opens (creating if needed) a file-backed store: creates the parent
    /// directory, enables WAL journal mode + a busy timeout so the CLI and
    /// daemon can both hold connections open concurrently, then migrates.
    pub(crate) fn open(path: &Path) -> Result<AskStore, AppError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                AppError::new(
                    ErrorKind::Internal,
                    format!("failed to create db directory {}: {e}", parent.display()),
                )
            })?;
        }

        let mut conn = Connection::open(path).map_err(map_sqlite_err)?;
        // busy_timeout comes before anything that can take a lock so every
        // later statement waits its turn instead of failing immediately.
        conn.busy_timeout(BUSY_TIMEOUT).map_err(map_sqlite_err)?;
        enable_wal(&conn)?;
        migrate(&mut conn)?;
        Ok(AskStore { conn })
    }

    /// Records all of what `record` writes, or nothing.
    pub(crate) fn atomically(
        &self,
        record: impl FnOnce(&Self) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        let tx = self.conn.unchecked_transaction().map_err(map_sqlite_err)?;
        record(self)?;
        tx.commit().map_err(map_sqlite_err)
    }

    /// Opens an in-memory store for tests. WAL mode is meaningless for
    /// `:memory:` databases, so it's skipped here. `cfg(test)`-only: every
    /// caller is a test, so it would otherwise report as dead code in a
    /// non-test build.
    #[cfg(test)]
    pub(crate) fn open_in_memory() -> Result<AskStore, AppError> {
        let mut conn = Connection::open_in_memory().map_err(map_sqlite_err)?;
        migrate(&mut conn)?;
        Ok(AskStore { conn })
    }

    /// Inserts a new `pending` ask. `options` is stored as a JSON array;
    /// timestamps are normalized to canonical UTC (see [`normalize_utc`]).
    pub(crate) fn insert_ask(&self, ask: NewAsk) -> Result<(), AppError> {
        let options_json = serde_json::to_string(&ask.options).map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!("failed to serialize ask options: {e}"),
            )
        })?;
        let allowed_users_json = serde_json::to_string(&ask.allowed_users).map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!("failed to serialize ask allowed users: {e}"),
            )
        })?;
        let created_at = normalize_utc(&self.conn, &ask.created_at)?;
        let timeout_at = normalize_utc(&self.conn, &ask.timeout_at)?;
        self.conn
            .execute(
                "INSERT INTO asks (
                    ask_id, channel_id, question, options, allow_text,
                    allowed_users, multi_select,
                    status, created_at, timeout_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?9)",
                params![
                    ask.ask_id,
                    ask.channel_id,
                    ask.question,
                    options_json,
                    ask.allow_text,
                    allowed_users_json,
                    ask.multi_select,
                    created_at,
                    timeout_at,
                ],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Counts asks still awaiting a response. Read-only, used by
    /// `daemon status` to report the outstanding-question backlog.
    pub(crate) fn count_pending(&self) -> Result<usize, AppError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM asks WHERE status = 'pending'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count as usize)
            .map_err(map_sqlite_err)
    }

    pub(crate) fn get_ask(&self, ask_id: &str) -> Result<Option<AskRecord>, AppError> {
        self.conn
            .query_row(
                &format!("SELECT {ASK_COLUMNS} FROM asks WHERE ask_id = ?1"),
                params![ask_id],
                row_to_record,
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Adopts `(kind, value, answered_by, answered_at)` as the ask's answer
    /// iff it is still `pending` — the `WHERE status = 'pending'` guard is
    /// the sole concurrency-resolution point: whichever caller's UPDATE
    /// commits first flips the row and wins the race, so a losing caller
    /// simply gets `false` back rather than corrupting the winner's answer.
    pub(crate) fn try_answer(
        &self,
        ask_id: &str,
        kind: &str,
        value: &str,
        answered_by: &str,
        answered_at: &str,
    ) -> Result<bool, AppError> {
        let answered_at = normalize_utc(&self.conn, answered_at)?;
        let changed = self
            .conn
            .execute(
                "UPDATE asks SET status = 'answered', kind = ?1, value = ?2,
                    answered_by = ?3, answered_at = ?4
                 WHERE ask_id = ?5 AND status = 'pending'",
                params![kind, value, answered_by, answered_at, ask_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(changed == 1)
    }

    /// Same conditional-update pattern as `try_answer`, transitioning to
    /// `timed_out` instead. Returns `false` if the ask was no longer pending.
    pub(crate) fn try_timeout(&self, ask_id: &str) -> Result<bool, AppError> {
        let changed = self
            .conn
            .execute(
                "UPDATE asks SET status = 'timed_out' WHERE ask_id = ?1 AND status = 'pending'",
                params![ask_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(changed == 1)
    }

    /// Transitions every `pending` ask whose `timeout_at` has passed `now`
    /// to `timed_out` and returns the transitioned records (for the daemon
    /// to disable their buttons). A single conditional UPDATE with
    /// RETURNING keeps the same `status = 'pending'` race guard as
    /// `try_answer`/`try_timeout` while avoiding a per-row query loop.
    /// `now` is normalized first so the plain string comparison against the
    /// (normalized-at-write) `timeout_at` column agrees with time order.
    pub(crate) fn expire_due(&self, now: &str) -> Result<Vec<AskRecord>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        let mut stmt = self
            .conn
            .prepare(&format!(
                "UPDATE asks SET status = 'timed_out'
                 WHERE status = 'pending' AND timeout_at <= ?1
                 RETURNING {ASK_COLUMNS}"
            ))
            .map_err(map_sqlite_err)?;
        stmt.query_map(params![now], row_to_record)
            .map_err(map_sqlite_err)?
            .collect::<rusqlite::Result<Vec<AskRecord>>>()
            .map_err(map_sqlite_err)
    }

    /// Deletes resolved (answered/timed_out) asks whose `created_at` is
    /// older than `retention_days` before `now`, returning the count
    /// removed. Pending rows are never deleted regardless of age — an
    /// unresolved question silently vanishing would be data loss — and neither
    /// is one whose answer an Orca chat still waits for. The
    /// cutoff is precomputed once (SQLite's own `datetime()` modifiers do
    /// the day arithmetic, failing fast on a malformed `now`), so the
    /// DELETE compares the indexed-friendly bare column instead of wrapping
    /// every row's `created_at` in a function call.
    pub(crate) fn cleanup(&self, retention_days: u32, now: &str) -> Result<usize, AppError> {
        let cutoff: Option<String> = self
            .conn
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', datetime(?1, ?2))",
                params![now, format!("-{retention_days} days")],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)?;
        let cutoff = cutoff.ok_or_else(|| {
            AppError::new(
                ErrorKind::Internal,
                format!("invalid timestamp for cleanup cutoff: {now}"),
            )
        })?;

        self.conn
            .execute(
                "DELETE FROM deliveries WHERE state != 'pending' AND created_at < ?1",
                params![cutoff],
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                "DELETE FROM asks WHERE status != 'pending' AND created_at < ?1
                 AND NOT EXISTS (
                    SELECT 1 FROM deliveries
                    WHERE state = 'pending' AND conversation_key = 'ask:' || ask_id
                 )",
                params![cutoff],
            )
            .map_err(map_sqlite_err)
    }
}

/// Single source of the `asks` column list shared by every statement that
/// yields full records (`get_ask` SELECT, `expire_due` RETURNING), so
/// `row_to_record`'s named lookups always have every column available.
const ASK_COLUMNS: &str = "ask_id, channel_id, question, options, allow_text, \
    allowed_users, multi_select, status, kind, value, answered_by, created_at, timeout_at, answered_at";

fn row_to_record(row: &Row<'_>) -> rusqlite::Result<AskRecord> {
    Ok(AskRecord {
        ask_id: row.get("ask_id")?,
        channel_id: row.get("channel_id")?,
        question: row.get("question")?,
        options: row.get::<_, OptionsJson>("options")?.0,
        allow_text: row.get("allow_text")?,
        allowed_users: row.get::<_, UserIdsJson>("allowed_users")?.0,
        multi_select: row.get("multi_select")?,
        status: row.get("status")?,
        kind: row.get("kind")?,
        value: row.get("value")?,
        answered_by: row.get("answered_by")?,
        created_at: row.get("created_at")?,
        timeout_at: row.get("timeout_at")?,
        answered_at: row.get("answered_at")?,
    })
}

/// Switches the connection's journal mode to WAL, retrying on SQLITE_BUSY.
/// The retry loop (rather than trusting busy_timeout) is deliberate: the WAL
/// transition needs brief exclusive locks and SQLite skips the busy handler
/// for parts of that lock dance, so two connections racing the first open of
/// a fresh database see an immediate "database is locked" despite the
/// timeout. Once the racing winner completes the switch, WAL is persistent in
/// the file and the loser's retry is a cheap no-op that reports "wal".
fn enable_wal(conn: &Connection) -> Result<(), AppError> {
    const RETRY_SLEEP: std::time::Duration = std::time::Duration::from_millis(10);
    let deadline = std::time::Instant::now() + BUSY_TIMEOUT;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Ok(()) => return Ok(()),
            Err(err) if is_busy(&err) && std::time::Instant::now() < deadline => {
                std::thread::sleep(RETRY_SLEEP);
            }
            Err(err) => return Err(map_sqlite_err(err)),
        }
    }
}

/// SQLITE_BUSY ("database is locked") and SQLITE_LOCKED — the transient
/// lock-contention outcomes worth retrying, as opposed to real errors.
fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Version the migration blocks in [`migrate`] bring the schema up to.
const LATEST_SCHEMA_VERSION: i64 = 9;

/// Applies pending schema migrations, tracked via a single-row
/// `schema_version` table. Safe to call on every `open` — a database already
/// at the latest version returns after one plain SELECT, without taking the
/// writer lock: `ask wait` polling opens a connection per poll, and a
/// `BEGIN IMMEDIATE` on each of those would contend with the daemon's
/// 3-second interaction-response writes for no reason. SP3/SP4 (message
/// cache, event subscription) grow the same DB file by appending
/// `if current < N` migration blocks here rather than introducing a new
/// store.
///
/// When migration is needed, the version re-check + DDL + version-stamp run
/// inside one `BEGIN IMMEDIATE` transaction: a crash mid-migration rolls
/// back to a clean slate, and two processes racing the first open serialize
/// on the write lock (the loser waits within busy_timeout, then re-reads the
/// version inside the transaction and skips). `IF NOT EXISTS` on the DDL is
/// a second line of defense for a database left half-migrated by a
/// pre-transaction binary.
fn migrate(conn: &mut Connection) -> Result<(), AppError> {
    if read_schema_version(conn)? >= LATEST_SCHEMA_VERSION {
        return Ok(());
    }

    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(map_sqlite_err)?;

    tx.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")
        .map_err(map_sqlite_err)?;

    // Re-read under the write lock: another process may have migrated between
    // the unlocked fast-path read above and this transaction's start.
    let current: i64 = tx
        .query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
            row.get(0)
        })
        .optional()
        .map_err(map_sqlite_err)?
        .unwrap_or(0);

    if current < 1 {
        tx.execute_batch(CREATE_ASKS_SQL).map_err(map_sqlite_err)?;
        tx.execute_batch("INSERT INTO schema_version (version) VALUES (1)")
            .map_err(map_sqlite_err)?;
    }
    if current < 2 {
        tx.execute_batch(MIGRATE_ASKS_V2_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 2")
            .map_err(map_sqlite_err)?;
    }
    if current < 3 {
        tx.execute_batch(thread_chat::CREATE_THREAD_CHATS_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 3")
            .map_err(map_sqlite_err)?;
    }
    if current < 4 {
        tx.execute_batch(channel_listen::CREATE_CHANNEL_LISTENS_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 4")
            .map_err(map_sqlite_err)?;
    }
    if current < 5 {
        tx.execute_batch(channel_listen::ADD_TAKES_PLAIN_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 5")
            .map_err(map_sqlite_err)?;
    }
    if current < 6 {
        tx.execute_batch(delivery::CREATE_DELIVERIES_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch(unjudged::CREATE_UNJUDGED_MESSAGES_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 6")
            .map_err(map_sqlite_err)?;
    }
    if current < 7 {
        tx.execute_batch(channel_listen::ADD_ASKED_UNTIL_SQL)
            .map_err(map_sqlite_err)?;
        for column in [
            channel_listen::ADD_IS_ANSWER_SQL,
            thread_chat::ADD_TAKEN_OVER_AT_SQL,
            thread_chat::ADD_LEFT_AT_SQL,
        ] {
            tx.execute_batch(column).map_err(map_sqlite_err)?;
        }
        tx.execute_batch(thread_chat::ADD_JOINED_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 7")
            .map_err(map_sqlite_err)?;
    }
    if current < 8 {
        tx.execute_batch(missed::CREATE_MISSED_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 8")
            .map_err(map_sqlite_err)?;
    }
    if current < 9 {
        tx.execute_batch(logged_drop::CREATE_LOGGED_DROPS_SQL)
            .map_err(map_sqlite_err)?;
        tx.execute_batch("UPDATE schema_version SET version = 9")
            .map_err(map_sqlite_err)?;
    }

    tx.commit().map_err(map_sqlite_err)
}

/// Lock-free schema version probe for the `migrate` fast path. A database
/// without a `schema_version` table (fresh file, or pre-migration crash
/// before the table existed) reads as version 0 — checked via sqlite_master
/// rather than by pattern-matching a "no such table" error.
fn read_schema_version(conn: &Connection) -> Result<i64, AppError> {
    let table_exists: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_version')",
            [],
            |row| row.get(0),
        )
        .map_err(map_sqlite_err)?;
    if !table_exists {
        return Ok(0);
    }
    conn.query_row("SELECT version FROM schema_version LIMIT 1", [], |row| {
        row.get(0)
    })
    .optional()
    .map_err(map_sqlite_err)
    .map(|version| version.unwrap_or(0))
}

/// v1 DDL. Shared with the partial-migration recovery test, which uses it to
/// reproduce a crash between table creation and the version stamp.
const CREATE_ASKS_SQL: &str = "CREATE TABLE IF NOT EXISTS asks (
    ask_id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL,
    question TEXT NOT NULL,
    options TEXT NOT NULL CHECK (json_valid(options)),
    allow_text INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'answered', 'timed_out')),
    kind TEXT,
    value TEXT,
    answered_by TEXT,
    created_at TEXT NOT NULL,
    timeout_at TEXT NOT NULL,
    answered_at TEXT
)";

/// v2: per-ask answer allow-list (JSON array, `[]` = anyone) and the
/// select-menu multi-choice flag. Defaults keep rows written by a v1 binary
/// valid and behaving exactly as before.
const MIGRATE_ASKS_V2_SQL: &str = "
    ALTER TABLE asks ADD COLUMN allowed_users TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE asks ADD COLUMN multi_select INTEGER NOT NULL DEFAULT 0;";

/// Normalizes a timestamp to canonical UTC (`YYYY-MM-DDTHH:MM:SSZ`, fixed
/// width) via SQLite's own datetime parsing — offset forms like `+09:00`
/// are converted to UTC, so the plain lexicographic comparisons used by
/// `expire_due`/`cleanup` agree with time order. An unparseable input
/// (SQLite yields NULL) fails fast instead of being stored raw, where it
/// would silently corrupt every later comparison.
fn normalize_utc(conn: &Connection, raw: &str) -> Result<String, AppError> {
    let normalized: Option<String> = conn
        .query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', datetime(?1))",
            params![raw],
            |row| row.get(0),
        )
        .map_err(map_sqlite_err)?;
    normalized.ok_or_else(|| {
        AppError::new(
            ErrorKind::Internal,
            format!("invalid RFC3339 timestamp: {raw}"),
        )
    })
}

fn map_sqlite_err(err: rusqlite::Error) -> AppError {
    AppError::new(ErrorKind::Internal, format!("sqlite error: {err}"))
}

mod ask_answer;
mod channel_listen;
mod delivery;
mod logged_drop;
mod missed;
mod thread_chat;
mod unjudged;

pub(crate) use ask_answer::{Adoption, AskAnswer, KIND_MULTI_CHOICE, NewAnswer};
pub(crate) use channel_listen::OpenQuestion;
pub(crate) use delivery::{DeliveryEnd, NewDelivery, PendingDelivery};
pub(crate) use missed::MissedPlace;
pub(crate) use unjudged::UnjudgedMessage;

#[cfg(test)]
mod tests;
