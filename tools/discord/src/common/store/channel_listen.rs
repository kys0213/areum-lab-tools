//! Questions the bot posted in a channel or thread: until when plain messages
//! (no mention, no reply) there count as answers, and until when people may
//! still be answering at all. The Orca chat that receives the answers is the
//! question's `thread_chats` entry.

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

/// A question people may still be answering and the Orca chat that asked it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenQuestion {
    pub(crate) question_id: String,
    pub(crate) chat_id: String,
    /// Whether plain messages count as answers to it now.
    pub(crate) takes_plain: bool,
    /// Only an answer to somebody: nobody is expected to answer it.
    pub(crate) is_answer: bool,
}

/// v5 DDL. `takes_plain` is 0 for a question that takes only replies: its row
/// just tells that a chat asked there.
pub(super) const ADD_TAKES_PLAIN_SQL: &str =
    "ALTER TABLE channel_listens ADD COLUMN takes_plain INTEGER NOT NULL DEFAULT 1";

/// v7 DDL. Older versions leave it empty in the rows they write, and read
/// `expires_at` alone.
pub(super) const ADD_ASKED_UNTIL_SQL: &str =
    "ALTER TABLE channel_listens ADD COLUMN asked_until TEXT NOT NULL DEFAULT ''";

/// v7 DDL. An answer is noted only to tell which chat spoke last in a thread.
pub(super) const ADD_IS_ANSWER_SQL: &str =
    "ALTER TABLE channel_listens ADD COLUMN is_answer INTEGER NOT NULL DEFAULT 0";

/// Until when people may be answering the question of a row.
const OPEN_UNTIL: &str = "max(asked_until, expires_at)";

impl AskStore {
    #[cfg(test)]
    pub(crate) fn listen_in_channel(
        &self,
        channel_id: &str,
        question_id: &str,
        expires_at: &str,
    ) -> Result<(), AppError> {
        self.note_question(channel_id, question_id, expires_at, Some(expires_at))
    }

    /// Remembers until `asked_until` that `question_id` was asked in
    /// `channel_id`, and takes plain messages there as answers until
    /// `plain_until`. Drops rows a day past their deadline: a message written
    /// before it may still be judged until then.
    pub(crate) fn note_question(
        &self,
        channel_id: &str,
        question_id: &str,
        asked_until: &str,
        plain_until: Option<&str>,
    ) -> Result<(), AppError> {
        let now = normalize_utc(&self.conn, &now_rfc3339())?;
        let asked_until = normalize_utc(&self.conn, asked_until)?;
        let expires_at = match plain_until {
            Some(until) => normalize_utc(&self.conn, until)?,
            None => now.clone(),
        };
        self.conn
            .execute(
                &format!(
                    "DELETE FROM channel_listens
                     WHERE {OPEN_UNTIL} <= strftime('%Y-%m-%dT%H:%M:%SZ', ?1, '-1 day')"
                ),
                params![now],
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                "INSERT INTO channel_listens
                    (channel_id, question_id, expires_at, takes_plain, asked_until)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(channel_id, question_id) DO UPDATE SET
                    expires_at = excluded.expires_at,
                    takes_plain = excluded.takes_plain,
                    asked_until = excluded.asked_until",
                params![
                    channel_id,
                    question_id,
                    expires_at,
                    plain_until.is_some(),
                    asked_until
                ],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Remembers like [`Self::note_question`] that `answer_id` was posted, but
    /// not as a question.
    pub(crate) fn note_answer(
        &self,
        channel_id: &str,
        answer_id: &str,
        until: &str,
    ) -> Result<(), AppError> {
        self.note_question(channel_id, answer_id, until, None)?;
        self.conn
            .execute(
                "UPDATE channel_listens SET is_answer = 1
                 WHERE channel_id = ?1 AND question_id = ?2",
                params![channel_id, answer_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Whether `chat_id` asked something after `message_id`, in `channel_id`
    /// or, without one, anywhere.
    pub(crate) fn has_asked_since(
        &self,
        channel_id: Option<&str>,
        chat_id: &str,
        message_id: &str,
    ) -> Result<bool, AppError> {
        self.conn
            .query_row(
                &format!(
                    "SELECT EXISTS (
                        SELECT 1 FROM channel_listens
                        JOIN thread_chats ON thread_id = question_id
                        WHERE (?1 IS NULL OR channel_id = ?1) AND chat_id = ?2 AND NOT is_answer
                            AND NOT {ASKED_BEFORE_MESSAGE}
                     )"
                ),
                params![channel_id, chat_id, message_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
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

    /// Everything chats asked or answered in `channel_id` before `message_id`
    /// that is remembered at `now`, newest first.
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
                "SELECT question_id, chat_id, takes_plain AND expires_at > ?2, is_answer
                     FROM channel_listens
                     JOIN thread_chats ON thread_id = question_id
                     WHERE channel_id = ?1 AND {OPEN_UNTIL} > ?2 AND {ASKED_BEFORE_MESSAGE}
                     ORDER BY length(question_id) DESC, question_id DESC"
            ))
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(params![channel_id, now, message_id], |row| {
                Ok(OpenQuestion {
                    question_id: row.get(0)?,
                    chat_id: row.get(1)?,
                    takes_plain: row.get(2)?,
                    is_answer: row.get(3)?,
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

    /// Closes `question_id`: nobody is expected to answer it any more. False
    /// when it was not (or no longer) taking plain messages. The row stays
    /// for messages written before that and judged later.
    pub(crate) fn close_question(&self, question_id: &str) -> Result<bool, AppError> {
        let now = normalize_utc(&self.conn, &now_rfc3339())?;
        let took_plain = self
            .conn
            .query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM channel_listens
                    WHERE question_id = ?1 AND takes_plain AND expires_at > ?2
                 )",
                params![question_id, now],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)?;
        self.conn
            .execute(
                &format!("{CLOSE_SQL} WHERE question_id = ?2"),
                params![now, question_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(took_plain)
    }

    /// Takes the chat out of a thread it only joined: neither the thread nor
    /// its questions there bring it plain messages any more. False when no
    /// chat joined `thread_id`.
    pub(crate) fn leave_thread(&self, thread_id: &str) -> Result<bool, AppError> {
        let now = normalize_utc(&self.conn, &now_rfc3339())?;
        let tx = self.conn.unchecked_transaction().map_err(map_sqlite_err)?;
        tx.execute(
            &format!(
                "{CLOSE_SQL} WHERE channel_id = ?2 AND question_id IN (
                    SELECT asked.thread_id FROM thread_chats AS asked
                    JOIN thread_chats AS thread ON thread.chat_id = asked.chat_id
                    WHERE thread.thread_id = ?2 AND thread.joined AND thread.left_at = ''
                 )"
            ),
            params![now, thread_id],
        )
        .map_err(map_sqlite_err)?;
        let left = tx
            .execute(
                "UPDATE thread_chats SET left_at = ?1
                 WHERE thread_id = ?2 AND joined AND left_at = ''",
                params![now, thread_id],
            )
            .map_err(map_sqlite_err)?;
        tx.commit().map_err(map_sqlite_err)?;
        Ok(left > 0)
    }
}

const CLOSE_SQL: &str = "UPDATE channel_listens
    SET expires_at = min(expires_at, ?1), asked_until = min(asked_until, ?1)";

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
    fn chat_has_asked_since_a_message_in_that_channel_or_anywhere() {
        let store = AskStore::open_in_memory().unwrap();
        store.set_thread_chat("12", "chat-a", NOON).unwrap();
        store.note_question("c1", "12", ONE_PM, None).unwrap();

        for (channel, chat, message, expected) in [
            (Some("c1"), "chat-a", "11", true),
            (Some("c2"), "chat-a", "11", false),
            (None, "chat-a", "11", true),
            (None, "chat-a", "13", false),
            (None, "chat-b", "11", false),
        ] {
            let has_asked = store.has_asked_since(channel, chat, message).unwrap();
            assert_eq!(has_asked, expected, "{channel:?} {chat} {message}");
        }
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
    fn a_question_is_remembered_after_it_stops_taking_plain_messages() {
        let store = AskStore::open_in_memory().unwrap();
        for question in ["q1", "q2"] {
            store.set_thread_chat(question, "chat-b", NOON).unwrap();
        }
        store
            .note_question("c1", "q1", TWO_PM, Some(ONE_PM))
            .unwrap();
        store.note_question("c1", "q2", TWO_PM, None).unwrap();

        let open_at = |now| {
            let open = store.open_questions("c1", now, "z9").unwrap();
            open.into_iter()
                .map(|asked| (asked.question_id, asked.takes_plain))
                .collect::<Vec<_>>()
        };
        let asked = |id: &str, takes_plain| (id.to_owned(), takes_plain);
        assert_eq!(open_at(NOON), [asked("q2", false), asked("q1", true)]);
        assert_eq!(open_at(ONE_PM), [asked("q2", false), asked("q1", false)]);
        assert_eq!(open_at(TWO_PM), []);
        for (now, expected) in [(ONE_PM, true), (TWO_PM, false)] {
            let open = store.open_questions("c1", now, "z9").unwrap();
            assert_eq!(!open.is_empty(), expected, "{now}");
        }
    }

    #[test]
    fn closing_tells_only_whether_plain_messages_were_being_taken() {
        let later = crate::common::time::rfc3339_after_secs(60);
        let past = "2020-01-01T00:00:00Z";
        let store = AskStore::open_in_memory().unwrap();
        for (question, plain_until, expected) in [
            ("10", Some(later.as_str()), true),
            ("11", Some(past), false),
            ("12", None, false),
        ] {
            store.set_thread_chat(question, "chat-a", NOON).unwrap();
            store
                .note_question("c1", question, &later, plain_until)
                .unwrap();
            assert_eq!(store.close_question(question).unwrap(), expected);
            assert_eq!(
                store.open_questions("c1", NOON, "z9").unwrap(),
                [],
                "{question}"
            );
        }
    }

    #[test]
    fn leaving_a_joined_thread_ends_the_chats_questions_there_only() {
        let store = AskStore::open_in_memory().unwrap();
        for (question, chat) in [("10", "chat-a"), ("11", "chat-b"), ("12", "chat-a")] {
            store.set_thread_chat(question, chat, NOON).unwrap();
        }
        for (channel, question) in [("t1", "10"), ("t1", "11"), ("c1", "12")] {
            store.listen_in_channel(channel, question, TWO_PM).unwrap();
        }
        store.join_thread("t1", "chat-a", NOON).unwrap();

        assert!(store.leave_thread("t1").unwrap());

        assert_eq!(store.thread_chat("t1").unwrap(), None);
        let listened = |channel| store.listened_question(channel, NOON, "z9").unwrap();
        assert_eq!(listened("t1").as_deref(), Some("11"));
        assert_eq!(listened("c1").as_deref(), Some("12"));
        assert_eq!(store.thread_chat("10").unwrap().as_deref(), Some("chat-a"));
        assert!(!store.leave_thread("t1").unwrap());
        assert!(!store.leave_thread("10").unwrap());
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

    /// Versions that do not know `takes_plain` read `expires_at` alone.
    #[test]
    fn question_that_takes_only_replies_is_written_as_already_over() {
        let store = AskStore::open_in_memory().unwrap();
        store.note_question("c1", "10", TWO_PM, None).unwrap();
        store.note_answer("c1", "11", TWO_PM).unwrap();

        let over: i64 = store
            .conn
            .query_row(
                "SELECT count(*) FROM channel_listens WHERE expires_at <= ?1",
                params![now_rfc3339()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(over, 2);
    }
}
