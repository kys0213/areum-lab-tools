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

/// Holds for a question older than the message whose id is `?3`. Ids are
/// decimal snowflakes: the longer or lexicographically greater one is newer.
const ASKED_BEFORE_MESSAGE: &str = "(length(question_id), question_id) < (length(?3), ?3)";

/// A question still collecting answers and the Orca chat that asked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenQuestion {
    pub(crate) question_id: String,
    pub(crate) chat_id: String,
}

/// v5 DDL. `takes_plain` is 0 for a question that takes only replies: its row
/// just tells that a chat asked there.
pub(super) const ADD_TAKES_PLAIN_SQL: &str =
    "ALTER TABLE channel_listens ADD COLUMN takes_plain INTEGER NOT NULL DEFAULT 1";

impl AskStore {
    /// Treats plain messages in `channel_id` as answers to `question_id`
    /// until `expires_at`, and drops rows a day past their deadline: a message written
    /// before it may still be judged until then.
    pub(crate) fn listen_in_channel(
        &self,
        channel_id: &str,
        question_id: &str,
        expires_at: &str,
    ) -> Result<(), AppError> {
        self.record_question(channel_id, question_id, expires_at, true)
    }

    /// Remembers until `expires_at` that `question_id` was asked in the thread
    /// without taking its plain messages.
    pub(crate) fn note_question_in_thread(
        &self,
        thread_id: &str,
        question_id: &str,
        expires_at: &str,
    ) -> Result<(), AppError> {
        self.record_question(thread_id, question_id, expires_at, false)
    }

    /// Whether a chat other than `chat_id` (any chat for `None`) asked
    /// something in the thread that `message_id` may be answering.
    pub(crate) fn has_question_of_another_chat(
        &self,
        thread_id: &str,
        chat_id: Option<&str>,
        now: &str,
        message_id: &str,
    ) -> Result<bool, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                &format!(
                    "SELECT EXISTS (
                        SELECT 1 FROM channel_listens
                        JOIN thread_chats ON thread_id = question_id
                        WHERE channel_id = ?1 AND expires_at > ?2 AND {ASKED_BEFORE_MESSAGE}
                            AND chat_id IS NOT ?4
                     )"
                ),
                params![thread_id, now, message_id, chat_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    fn record_question(
        &self,
        channel_id: &str,
        question_id: &str,
        expires_at: &str,
        takes_plain: bool,
    ) -> Result<(), AppError> {
        let expires_at = normalize_utc(&self.conn, expires_at)?;
        let now = normalize_utc(&self.conn, &now_rfc3339())?;
        self.conn
            .execute(
                "DELETE FROM channel_listens
                 WHERE expires_at <= strftime('%Y-%m-%dT%H:%M:%SZ', ?1, '-1 day')",
                params![now],
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                "INSERT INTO channel_listens (channel_id, question_id, expires_at, takes_plain)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(channel_id, question_id) DO UPDATE SET
                    expires_at = excluded.expires_at,
                    takes_plain = excluded.takes_plain",
                params![channel_id, question_id, expires_at, takes_plain],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// The newest question `message_id` may be answering in `channel_id`,
    /// which is still collecting answers at `now`.
    pub(crate) fn listened_question(
        &self,
        channel_id: &str,
        now: &str,
        message_id: &str,
    ) -> Result<Option<String>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                &format!(
                    "SELECT question_id FROM channel_listens
                     WHERE channel_id = ?1 AND expires_at > ?2 AND takes_plain
                        AND {ASKED_BEFORE_MESSAGE}
                     ORDER BY length(question_id) DESC, question_id DESC
                     LIMIT 1"
                ),
                params![channel_id, now, message_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Every question asked in `channel_id` that `message_id` may be answering
    /// at `now`, newest first. In a thread that includes the ones that take
    /// only replies.
    pub(crate) fn open_questions(
        &self,
        channel_id: &str,
        now: &str,
        message_id: &str,
    ) -> Result<Vec<OpenQuestion>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        let mut statement = self
            .conn
            .prepare(&format!(
                "SELECT question_id, chat_id FROM channel_listens
                     JOIN thread_chats ON thread_id = question_id
                     WHERE channel_id = ?1 AND expires_at > ?2 AND {ASKED_BEFORE_MESSAGE}
                     ORDER BY length(question_id) DESC, question_id DESC"
            ))
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(params![channel_id, now, message_id], |row| {
                Ok(OpenQuestion {
                    question_id: row.get(0)?,
                    chat_id: row.get(1)?,
                })
            })
            .map_err(map_sqlite_err)?;
        rows.collect::<Result<_, _>>().map_err(map_sqlite_err)
    }

    /// Until when `channel_id` takes plain messages as answers to
    /// `question_id`; `None` when that is over.
    pub(crate) fn listening_until(
        &self,
        channel_id: &str,
        question_id: &str,
        now: &str,
    ) -> Result<Option<String>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                "SELECT expires_at FROM channel_listens
                 WHERE channel_id = ?1 AND question_id = ?2 AND expires_at > ?3 AND takes_plain",
                params![channel_id, question_id, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Whether any channel is taking plain messages as answers at `now`.
    pub(crate) fn is_any_channel_open(&self, now: &str) -> Result<bool, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM channel_listens WHERE expires_at > ?1 AND takes_plain
                 )",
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
            store
                .listened_question("c1", NOON, "z9")
                .unwrap()
                .as_deref(),
            Some("q1")
        );
        assert_eq!(store.listened_question("c2", NOON, "z9").unwrap(), None);
        assert_eq!(store.listened_question("c1", ONE_PM, "z9").unwrap(), None);
    }

    #[test]
    fn the_newest_open_question_wins_and_the_older_one_resumes_after_it() {
        let store = AskStore::open_in_memory().unwrap();
        store.listen_in_channel("c1", "q1", TWO_PM).unwrap();
        store.listen_in_channel("c1", "q2", ONE_PM).unwrap();

        let question_at = |now| store.listened_question("c1", now, "z9").unwrap();
        assert_eq!(question_at(NOON).as_deref(), Some("q2"));
        assert_eq!(question_at(ONE_PM).as_deref(), Some("q1"));
        assert_eq!(question_at(TWO_PM), None);
    }

    #[test]
    fn question_just_past_its_deadline_is_kept_for_answers_judged_late() {
        let store = AskStore::open_in_memory().unwrap();
        let past = crate::common::time::rfc3339_before_secs;
        store.listen_in_channel("c1", "q1", &past(60)).unwrap();
        store
            .listen_in_channel("c1", "q0", &past(2 * 24 * 60 * 60))
            .unwrap();
        store.listen_in_channel("c2", "q2", TWO_PM).unwrap();

        let written = past(120);
        let question = store.listened_question("c1", &written, "z9").unwrap();
        assert_eq!(question.as_deref(), Some("q1"));
        let long_ago = past(3 * 24 * 60 * 60);
        let open = store.open_questions("c1", &long_ago, "z9").unwrap();
        assert!(open.iter().all(|q| q.question_id != "q0"), "{open:?}");
    }
}
