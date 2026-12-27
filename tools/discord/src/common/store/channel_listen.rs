//! Channels whose plain messages (no mention, no reply) currently count as
//! answers to a question the bot posted there. A row names the question; the
//! Orca chat that receives the answers is the question's `thread_chats` entry.

use rusqlite::{OptionalExtension, params};

use crate::common::error::AppError;
use crate::common::time::now_rfc3339;

use super::{AskStore, map_sqlite_err, normalize_utc};

/// v4 DDL. A channel can have several open questions with their own deadlines.
pub(super) const CREATE_CHANNEL_LISTENS_SQL: &str = "CREATE TABLE IF NOT EXISTS channel_listens (
    channel_id TEXT NOT NULL,
    question_id TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    PRIMARY KEY (channel_id, question_id)
)";

/// A question still collecting answers and the Orca chat that asked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenQuestion {
    pub(crate) question_id: String,
    pub(crate) chat_id: String,
}

impl AskStore {
    /// Treats plain messages in `channel_id` as answers to `question_id`
    /// until `expires_at`, and drops rows whose deadline has passed.
    pub(crate) fn listen_in_channel(
        &self,
        channel_id: &str,
        question_id: &str,
        expires_at: &str,
    ) -> Result<(), AppError> {
        let expires_at = normalize_utc(&self.conn, expires_at)?;
        let now = normalize_utc(&self.conn, &now_rfc3339())?;
        self.conn
            .execute(
                "DELETE FROM channel_listens WHERE expires_at <= ?1",
                params![now],
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                "INSERT INTO channel_listens (channel_id, question_id, expires_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(channel_id, question_id) DO UPDATE SET
                    expires_at = excluded.expires_at",
                params![channel_id, question_id, expires_at],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// The newest question `channel_id` is still collecting answers for at
    /// `now`. Message ids are decimal snowflakes, so the longer or
    /// lexicographically greater one is newer.
    pub(crate) fn listened_question(
        &self,
        channel_id: &str,
        now: &str,
    ) -> Result<Option<String>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                "SELECT question_id FROM channel_listens
                 WHERE channel_id = ?1 AND expires_at > ?2
                 ORDER BY length(question_id) DESC, question_id DESC
                 LIMIT 1",
                params![channel_id, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Every question `channel_id` is still collecting answers for at `now`,
    /// newest first.
    pub(crate) fn open_questions(
        &self,
        channel_id: &str,
        now: &str,
    ) -> Result<Vec<OpenQuestion>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        let mut statement = self
            .conn
            .prepare(
                "SELECT question_id, chat_id FROM channel_listens
                 JOIN thread_chats ON thread_id = question_id
                 WHERE channel_id = ?1 AND expires_at > ?2
                 ORDER BY length(question_id) DESC, question_id DESC",
            )
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(params![channel_id, now], |row| {
                Ok(OpenQuestion {
                    question_id: row.get(0)?,
                    chat_id: row.get(1)?,
                })
            })
            .map_err(map_sqlite_err)?;
        rows.collect::<Result<_, _>>().map_err(map_sqlite_err)
    }

    /// Whether any channel is collecting answers at `now`.
    pub(crate) fn is_any_channel_open(&self, now: &str) -> Result<bool, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM channel_listens WHERE expires_at > ?1)",
                params![now],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// Ends collecting plain messages for `question_id`; false when it was
    /// not (or no longer) being done.
    pub(crate) fn stop_listening(&self, question_id: &str) -> Result<bool, AppError> {
        let now = normalize_utc(&self.conn, &now_rfc3339())?;
        let stopped = self
            .conn
            .execute(
                "DELETE FROM channel_listens WHERE question_id = ?1 AND expires_at > ?2",
                params![question_id, now],
            )
            .map_err(map_sqlite_err)?;
        Ok(stopped > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: &str = "2026-12-28T12:00:00Z";
    const ONE_PM: &str = "2026-12-28T13:00:00Z";
    const TWO_PM: &str = "2026-12-28T14:00:00Z";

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
    fn the_newest_open_question_wins_and_the_older_one_resumes_after_it() {
        let store = AskStore::open_in_memory().unwrap();
        store.listen_in_channel("c1", "q1", TWO_PM).unwrap();
        store.listen_in_channel("c1", "q2", ONE_PM).unwrap();

        let question_at = |now| store.listened_question("c1", now).unwrap();
        assert_eq!(question_at(NOON).as_deref(), Some("q2"));
        assert_eq!(question_at(ONE_PM).as_deref(), Some("q1"));
        assert_eq!(question_at(TWO_PM), None);
    }
}
