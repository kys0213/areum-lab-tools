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

impl AskStore {
    /// The Orca chat that continues `thread_id`, if one was recorded.
    pub(crate) fn thread_chat(&self, thread_id: &str) -> Result<Option<String>, AppError> {
        self.conn
            .query_row(
                "SELECT chat_id FROM thread_chats WHERE thread_id = ?1",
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
        let updated_at = normalize_utc(&self.conn, now)?;
        self.conn
            .execute(
                "INSERT INTO thread_chats (thread_id, chat_id, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(thread_id) DO UPDATE SET
                    chat_id = excluded.chat_id,
                    updated_at = excluded.updated_at",
                params![thread_id, chat_id, updated_at],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Records the Orca chat unless one is already recorded for `thread_id`.
    pub(crate) fn set_thread_chat_if_absent(
        &self,
        thread_id: &str,
        chat_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        let updated_at = normalize_utc(&self.conn, now)?;
        self.conn
            .execute(
                "INSERT INTO thread_chats (thread_id, chat_id, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(thread_id) DO NOTHING",
                params![thread_id, chat_id, updated_at],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Brings what people write in an existing thread to the chat that posted
    /// in it, unless the thread already has a chat.
    pub(crate) fn join_thread(
        &self,
        thread_id: &str,
        chat_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        let updated_at = normalize_utc(&self.conn, now)?;
        self.conn
            .execute(
                "INSERT INTO thread_chats (thread_id, chat_id, updated_at, joined)
                 VALUES (?1, ?2, ?3, 1)
                 ON CONFLICT(thread_id) DO NOTHING",
                params![thread_id, chat_id, updated_at],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Whether the chat of `thread_id` only joined it.
    pub(crate) fn is_joined_thread(&self, thread_id: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM thread_chats WHERE thread_id = ?1 AND joined)",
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
    pub(crate) fn replace_chat(&self, from: &str, to: &str) -> Result<(), AppError> {
        self.conn
            .execute(
                "UPDATE thread_chats SET chat_id = ?2 WHERE chat_id = ?1",
                params![from, to],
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
