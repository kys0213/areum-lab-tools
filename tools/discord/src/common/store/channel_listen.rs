//! Channels whose plain messages (no mention, no reply) currently count as
//! answers to a question the bot posted there. A row names the question; the
//! Orca chat that receives the answers is the question's `thread_chats` entry.

use rusqlite::{OptionalExtension, params};

use crate::common::error::AppError;

use super::{AskStore, map_sqlite_err, normalize_utc};

/// v4 DDL. One open question per channel: a newer one replaces the older,
/// whose replies and thread still reach their own chat.
pub(super) const CREATE_CHANNEL_LISTENS_SQL: &str = "CREATE TABLE IF NOT EXISTS channel_listens (
    channel_id TEXT PRIMARY KEY,
    question_id TEXT NOT NULL,
    expires_at TEXT NOT NULL
)";

impl AskStore {
    /// Treats plain messages in `channel_id` as answers to `question_id`
    /// until `expires_at`.
    pub(crate) fn listen_in_channel(
        &self,
        channel_id: &str,
        question_id: &str,
        expires_at: &str,
    ) -> Result<(), AppError> {
        let expires_at = normalize_utc(&self.conn, expires_at)?;
        self.conn
            .execute(
                "INSERT INTO channel_listens (channel_id, question_id, expires_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(channel_id) DO UPDATE SET
                    question_id = excluded.question_id,
                    expires_at = excluded.expires_at",
                params![channel_id, question_id, expires_at],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// The question `channel_id` is still collecting answers for at `now`.
    pub(crate) fn listened_question(
        &self,
        channel_id: &str,
        now: &str,
    ) -> Result<Option<String>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                "SELECT question_id FROM channel_listens
                 WHERE channel_id = ?1 AND expires_at > ?2",
                params![channel_id, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: &str = "2026-12-28T12:00:00Z";
    const ONE_PM: &str = "2026-12-28T13:00:00Z";

    #[test]
    fn question_is_listened_to_only_in_its_channel_and_before_the_deadline() {
        let store = AskStore::open_in_memory().unwrap();
        store.listen_in_channel("c1", "q1", ONE_PM).unwrap();

        assert_eq!(
            store.listened_question("c1", NOON).unwrap().as_deref(),
            Some("q1")
        );
        assert_eq!(store.listened_question("c2", NOON).unwrap(), None);
        assert_eq!(store.listened_question("c1", ONE_PM).unwrap(), None);
    }

    #[test]
    fn a_newer_question_replaces_the_older_one() {
        let store = AskStore::open_in_memory().unwrap();
        store.listen_in_channel("c1", "q1", ONE_PM).unwrap();
        store.listen_in_channel("c1", "q2", ONE_PM).unwrap();

        assert_eq!(
            store.listened_question("c1", NOON).unwrap().as_deref(),
            Some("q2")
        );
    }
}
