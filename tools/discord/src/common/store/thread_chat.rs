//! Discord thread -> Orca chat mapping. The daemon forwards the first message
//! of a conversation to a new Orca chat and records the chat here, so later
//! messages in the same thread continue that chat instead of opening another.
//! `send --orca-chat` records the bot's own message the same way, so answers
//! to it go back to the chat that asked.

use rusqlite::{OptionalExtension, params};

use crate::common::error::AppError;

use super::{AskStore, map_sqlite_err, normalize_utc};

/// v3 DDL. The key is the Discord thread id; a thread created from a message
/// shares that message's id, so a top-level message id works as the key of
/// the thread that will grow from it.
pub(super) const CREATE_THREAD_CHATS_SQL: &str = "CREATE TABLE IF NOT EXISTS thread_chats (
    thread_id TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL,
    updated_at TEXT NOT NULL
)";

/// v7 DDL. `joined` is 1 for a thread that already existed when the chat
/// posted in it: people may be talking about something else there.
pub(super) const ADD_JOINED_SQL: &str =
    "ALTER TABLE thread_chats ADD COLUMN joined INTEGER NOT NULL DEFAULT 0";

/// v7 DDL. When the chat got the entry from another chat; empty when it is the
/// first one.
pub(super) const ADD_TAKEN_OVER_AT_SQL: &str =
    "ALTER TABLE thread_chats ADD COLUMN taken_over_at TEXT NOT NULL DEFAULT ''";

/// v7 DDL. When the chat left the thread; empty while it is in it. The row
/// stays for messages written before that and judged later.
pub(super) const ADD_LEFT_AT_SQL: &str =
    "ALTER TABLE thread_chats ADD COLUMN left_at TEXT NOT NULL DEFAULT ''";

/// Takes `(thread, chat, now, joined)`.
const INSERT_SQL: &str =
    "INSERT INTO thread_chats (thread_id, chat_id, updated_at, joined) VALUES (?1, ?2, ?3, ?4)
     ON CONFLICT(thread_id) DO UPDATE SET
        taken_over_at = CASE WHEN chat_id = excluded.chat_id THEN taken_over_at
                             ELSE excluded.updated_at END,
        chat_id = excluded.chat_id,
        updated_at = excluded.updated_at,
        joined = excluded.joined,
        left_at = ''";

impl AskStore {
    /// The Orca chat that continues `thread_id`, if one was recorded.
    pub(crate) fn thread_chat(&self, thread_id: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT chat_id FROM thread_chats WHERE thread_id = ?1 AND left_at = ''",
                params![thread_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Records (or replaces) the Orca chat that continues `thread_id`.
    pub(crate) fn set_thread_chat(
        &self,
        thread_id: &str,
        chat_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        self.link_thread(thread_id, chat_id, now, false, "")
    }

    /// Records the Orca chat unless one is already recorded for `thread_id`.
    pub(crate) fn set_thread_chat_if_absent(
        &self,
        thread_id: &str,
        chat_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        self.link_thread(thread_id, chat_id, now, false, "WHERE left_at != ''")
    }

    /// Brings what people write in an existing thread to the chat that posted
    /// in it, unless the thread already has a chat.
    pub(crate) fn join_thread(
        &self,
        thread_id: &str,
        chat_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        self.link_thread(thread_id, chat_id, now, true, "WHERE left_at != ''")
    }

    /// `replaces`: the condition for replacing a row that is already there.
    fn link_thread(
        &self,
        thread_id: &str,
        chat_id: &str,
        now: &str,
        joined: bool,
        replaces: &str,
    ) -> Result<(), AppError> {
        let updated_at = normalize_utc(&self.conn, now)?;
        self.conn
            .execute(
                &format!("{INSERT_SQL} {replaces}"),
                params![thread_id, chat_id, updated_at, joined],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// The chat `thread_id` had at `at`, even if it has left since.
    pub(crate) fn thread_chat_at(
        &self,
        thread_id: &str,
        at: &str,
    ) -> Result<Option<String>, AppError> {
        let at = normalize_utc(&self.conn, at)?;
        self.conn
            .query_row(
                "SELECT chat_id FROM thread_chats
                 WHERE thread_id = ?1 AND (left_at = '' OR left_at > ?2)",
                params![thread_id, at],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Whether the chat of `thread_id` took it over from another one after `at`.
    pub(crate) fn is_taken_over_since(&self, thread_id: &str, at: &str) -> Result<bool, AppError> {
        let at = normalize_utc(&self.conn, at)?;
        self.conn
            .query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM thread_chats WHERE thread_id = ?1 AND taken_over_at >= ?2
                 )",
                params![thread_id, at],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// Whether the chat of `thread_id` only joined it.
    pub(crate) fn is_joined_thread(&self, thread_id: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM thread_chats WHERE thread_id = ?1 AND joined AND left_at = '')",
                params![thread_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// Whether `thread_id` got its chat only after `message_id` was written
    /// in it at `written_at`. Ids decide where there are any: the clock of this
    /// computer and Discord's differ.
    pub(crate) fn is_linked_after(
        &self,
        thread_id: &str,
        message_id: &str,
        written_at: &str,
    ) -> Result<bool, AppError> {
        let written_at = normalize_utc(&self.conn, written_at)?;
        self.conn
            .query_row(
                "SELECT NOT EXISTS (
                    SELECT 1 FROM deliveries
                    WHERE ?1 IN (conversation_key, message_id)
                        AND state NOT IN ('failed', 'deleted')
                        AND (length(message_id), message_id) < (length(?2), ?2)
                 ) AND coalesce(
                    (SELECT min((length(asked.question_id), asked.question_id)
                                >= (length(?2), ?2))
                     FROM channel_listens AS asked
                     JOIN thread_chats AS question ON question.thread_id = asked.question_id
                     WHERE ?1 IN (asked.channel_id, asked.question_id)
                        AND question.chat_id = thread.chat_id),
                    updated_at > ?3
                 )
                 FROM thread_chats AS thread WHERE thread_id = ?1",
                params![thread_id, message_id, written_at],
                |row| row.get(0),
            )
            .optional()
            .map(|is_after| is_after.unwrap_or(false))
            .map_err(map_sqlite_err)
    }

    /// Moves everything recorded for the chat `from` to the chat `to`.
    /// They stay as old as they were.
    pub(crate) fn replace_chat(&self, from: &str, to: &str, now: &str) -> Result<(), AppError> {
        let now = normalize_utc(&self.conn, now)?;
        self.conn
            .execute(
                "UPDATE thread_chats SET chat_id = ?2, taken_over_at = ?3 WHERE chat_id = ?1",
                params![from, to, now],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-11-25T01:02:03Z";

    #[test]
    fn unknown_thread_has_no_chat() {
        let store = AskStore::open_in_memory().unwrap();
        assert_eq!(store.thread_chat("t1").unwrap(), None);
    }

    #[test]
    fn recorded_chat_is_returned_for_its_thread_only() {
        let store = AskStore::open_in_memory().unwrap();
        store.set_thread_chat("t1", "chat-a", NOW).unwrap();

        assert_eq!(store.thread_chat("t1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(store.thread_chat("t2").unwrap(), None);
    }

    #[test]
    fn recording_again_replaces_the_chat() {
        let store = AskStore::open_in_memory().unwrap();
        store.set_thread_chat("t1", "chat-a", NOW).unwrap();
        store.set_thread_chat("t1", "chat-b", NOW).unwrap();

        assert_eq!(store.thread_chat("t1").unwrap().as_deref(), Some("chat-b"));
    }

    #[test]
    fn chat_joins_a_thread_again_after_leaving_it() {
        let store = AskStore::open_in_memory().unwrap();
        store.join_thread("t1", "chat-a", NOW).unwrap();
        store.join_thread("t1", "chat-b", NOW).unwrap();
        assert_eq!(store.thread_chat("t1").unwrap().as_deref(), Some("chat-a"));

        store.leave_thread("t1").unwrap();
        assert_eq!(store.thread_chat("t1").unwrap(), None);
        store.join_thread("t1", "chat-b", NOW).unwrap();
        assert_eq!(store.thread_chat("t1").unwrap().as_deref(), Some("chat-b"));
    }

    #[test]
    fn chat_that_replaced_another_one_has_the_thread_only_since_then() {
        let store = AskStore::open_in_memory().unwrap();
        let (before, after) = ("2026-11-25T01:00:00Z", "2026-11-25T01:05:00Z");
        store.set_thread_chat("t1", "chat-a", before).unwrap();
        store.set_thread_chat("t1", "chat-a", NOW).unwrap();
        assert!(!store.is_taken_over_since("t1", before).unwrap());

        store.set_thread_chat("t1", "chat-b", NOW).unwrap();
        assert!(store.is_taken_over_since("t1", before).unwrap());
        assert!(!store.is_taken_over_since("t1", after).unwrap());
    }

    /// Only a message that reached a chat, or still may, linked the thread.
    #[test]
    fn message_that_never_arrived_does_not_make_the_thread_linked_earlier() {
        use crate::common::store::{DeliveryEnd, NewDelivery};
        for (end, expected) in [
            (None, false),
            (Some(DeliveryEnd::Delivered), false),
            (Some(DeliveryEnd::Failed), true),
            (Some(DeliveryEnd::Deleted), true),
        ] {
            let store = AskStore::open_in_memory().unwrap();
            let opener = NewDelivery {
                message_id: "100".to_owned(),
                channel_id: "t1".to_owned(),
                guild_id: "g1".to_owned(),
                conversation_key: "t1".to_owned(),
                judgement: "{}".to_owned(),
                takes_replies: true,
            };
            store.accept_delivery(&opener, NOW).unwrap();
            if let Some(end) = end {
                store.end_delivery("100", end).unwrap();
            }
            store.set_thread_chat("t1", "chat-b", NOW).unwrap();

            let before = "2026-11-25T01:00:00Z";
            let got = store.is_linked_after("t1", "101", before).unwrap();
            assert_eq!(got, expected, "{end:?}");
        }
    }

    #[test]
    fn mapping_survives_reopening_the_file() {
        let path = std::env::temp_dir().join(format!(
            "areum-discord-thread-chat-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        AskStore::open(&path)
            .unwrap()
            .set_thread_chat("t1", "chat-a", NOW)
            .unwrap();

        let reopened = AskStore::open(&path).unwrap();
        assert_eq!(
            reopened.thread_chat("t1").unwrap().as_deref(),
            Some("chat-a")
        );
        std::fs::remove_file(&path).ok();
    }
}
