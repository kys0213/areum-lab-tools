//! Messages that may be for the bot but whose channel could not be looked up,
//! so nobody knows yet whether they are. Holds ids only: the message is read
//! from Discord again when it can be judged.

use rusqlite::params;

use crate::common::error::AppError;

use super::{AskStore, map_sqlite_err, normalize_utc};

/// v6 DDL.
pub(super) const CREATE_UNJUDGED_MESSAGES_SQL: &str =
    "CREATE TABLE IF NOT EXISTS unjudged_messages (
    message_id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL,
    guild_id TEXT NOT NULL,
    created_at TEXT NOT NULL
)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnjudgedMessage {
    pub(crate) message_id: String,
    pub(crate) channel_id: String,
    pub(crate) guild_id: String,
    pub(crate) age_secs: i64,
}

impl AskStore {
    pub(crate) fn keep_unjudged(
        &self,
        message_id: &str,
        channel_id: &str,
        guild_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        let created_at = normalize_utc(&self.conn, now)?;
        self.conn
            .execute(
                "INSERT INTO unjudged_messages (message_id, channel_id, guild_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(message_id) DO NOTHING",
                params![message_id, channel_id, guild_id, created_at],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    pub(crate) fn has_unjudged_in(&self, channel_id: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM unjudged_messages WHERE channel_id = ?1)",
                params![channel_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// In the order people wrote them.
    pub(crate) fn unjudged_messages(&self, now: &str) -> Result<Vec<UnjudgedMessage>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        let mut statement = self
            .conn
            .prepare(
                "SELECT message_id, channel_id, guild_id,
                        CAST(strftime('%s', ?1) AS INTEGER)
                            - CAST(strftime('%s', created_at) AS INTEGER)
                 FROM unjudged_messages
                 ORDER BY length(message_id), message_id",
            )
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(params![now], |row| {
                Ok(UnjudgedMessage {
                    message_id: row.get(0)?,
                    channel_id: row.get(1)?,
                    guild_id: row.get(2)?,
                    age_secs: row.get(3)?,
                })
            })
            .map_err(map_sqlite_err)?;
        rows.collect::<Result<_, _>>().map_err(map_sqlite_err)
    }

    pub(crate) fn forget_unjudged(&self, message_id: &str) -> Result<(), AppError> {
        self.conn
            .execute(
                "DELETE FROM unjudged_messages WHERE message_id = ?1",
                params![message_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }
}
