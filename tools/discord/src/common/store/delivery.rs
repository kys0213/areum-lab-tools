//! Messages accepted for the Orca forward and whether they arrived. A row is
//! written before the first attempt, so a crash, a stopped Orca or a refused
//! send leaves a message that is still owed. Holds ids only: what the message
//! says is read from Discord again when it is needed.

use rusqlite::params;

use crate::common::error::AppError;

use super::{AskStore, map_sqlite_err, normalize_utc};

/// v6 DDL. `judgement` is the daemon's own JSON; `takes_replies` says whether
/// replies to the message belong to its conversation.
pub(super) const CREATE_DELIVERIES_SQL: &str = "CREATE TABLE IF NOT EXISTS deliveries (
    message_id TEXT PRIMARY KEY,
    channel_id TEXT NOT NULL,
    guild_id TEXT NOT NULL,
    conversation_key TEXT NOT NULL,
    judgement TEXT NOT NULL CHECK (json_valid(judgement)),
    takes_replies INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending', 'delivered', 'failed', 'deleted')),
    warned INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewDelivery {
    pub(crate) message_id: String,
    pub(crate) channel_id: String,
    pub(crate) guild_id: String,
    pub(crate) conversation_key: String,
    pub(crate) judgement: String,
    pub(crate) takes_replies: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingDelivery {
    pub(crate) message_id: String,
    pub(crate) channel_id: String,
    pub(crate) guild_id: String,
    pub(crate) conversation_key: String,
    pub(crate) judgement: String,
    /// Whether the author was already shown that it is late.
    pub(crate) warned: bool,
    pub(crate) age_secs: i64,
}

/// A message that has arrived in a chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArrivedDelivery {
    pub(crate) channel_id: String,
    pub(crate) conversation_key: String,
    pub(crate) judgement: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeliveryEnd {
    Delivered,
    Failed,
    /// Its author deleted it first, so nobody is waiting for it.
    Deleted,
}

impl AskStore {
    /// False when the message was accepted before; nothing changes then.
    pub(crate) fn accept_delivery(&self, new: &NewDelivery, now: &str) -> Result<bool, AppError> {
        let created_at = normalize_utc(&self.conn, now)?;
        let inserted = self
            .conn
            .execute(
                "INSERT INTO deliveries (
                    message_id, channel_id, guild_id, conversation_key,
                    judgement, takes_replies, state, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7)
                 ON CONFLICT(message_id) DO NOTHING",
                params![
                    new.message_id,
                    new.channel_id,
                    new.guild_id,
                    new.conversation_key,
                    new.judgement,
                    new.takes_replies,
                    created_at,
                ],
            )
            .map_err(map_sqlite_err)?;
        Ok(inserted > 0)
    }

    /// Everything still owed, in the order people wrote it.
    pub(crate) fn pending_deliveries(&self, now: &str) -> Result<Vec<PendingDelivery>, AppError> {
        let now = normalize_utc(&self.conn, now)?;
        let mut statement = self
            .conn
            .prepare(
                "SELECT message_id, channel_id, guild_id, conversation_key, judgement, warned,
                        CAST(strftime('%s', ?1) AS INTEGER)
                            - CAST(strftime('%s', created_at) AS INTEGER)
                 FROM deliveries WHERE state = 'pending'
                 ORDER BY length(message_id), message_id",
            )
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(params![now], |row| {
                Ok(PendingDelivery {
                    message_id: row.get(0)?,
                    channel_id: row.get(1)?,
                    guild_id: row.get(2)?,
                    conversation_key: row.get(3)?,
                    judgement: row.get(4)?,
                    warned: row.get(5)?,
                    age_secs: row.get(6)?,
                })
            })
            .map_err(map_sqlite_err)?;
        rows.collect::<Result<_, _>>().map_err(map_sqlite_err)
    }

    pub(crate) fn end_delivery(&self, message_id: &str, end: DeliveryEnd) -> Result<(), AppError> {
        let state = match end {
            DeliveryEnd::Delivered => "delivered",
            DeliveryEnd::Failed => "failed",
            DeliveryEnd::Deleted => "deleted",
        };
        self.conn
            .execute(
                "UPDATE deliveries SET state = ?2 WHERE message_id = ?1",
                params![message_id, state],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    pub(crate) fn mark_delivery_warned(&self, message_id: &str) -> Result<(), AppError> {
        self.conn
            .execute(
                "UPDATE deliveries SET warned = 1 WHERE message_id = ?1",
                params![message_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Whether `message_id` was accepted, however it ended.
    pub(crate) fn has_delivery(&self, message_id: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM deliveries WHERE message_id = ?1)",
                params![message_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// What was written after `message_id` and has arrived in the conversation
    /// `key` or in `chat` already.
    pub(crate) fn newer_arrived(
        &self,
        message_id: &str,
        key: &str,
        chat: Option<&str>,
    ) -> Result<Vec<ArrivedDelivery>, AppError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT channel_id, conversation_key, judgement FROM deliveries
                 LEFT JOIN thread_chats ON thread_id = conversation_key
                 WHERE state = 'delivered'
                 AND (length(message_id), message_id) > (length(?1), ?1)
                 AND (conversation_key = ?2 OR chat_id = ?3)",
            )
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(params![message_id, key, chat], |row| {
                Ok(ArrivedDelivery {
                    channel_id: row.get(0)?,
                    conversation_key: row.get(1)?,
                    judgement: row.get(2)?,
                })
            })
            .map_err(map_sqlite_err)?;
        rows.collect::<Result<_, _>>().map_err(map_sqlite_err)
    }

    /// Whether `id` (a message replied to, or a thread) belongs to a
    /// conversation that has no recorded chat only because its message has not
    /// arrived.
    pub(crate) fn is_undelivered_conversation(&self, id: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM deliveries WHERE state != 'delivered'
                    AND ((message_id = ?1 AND takes_replies) OR conversation_key = ?1)
                 )",
                params![id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    pub(crate) fn count_undelivered(&self) -> Result<usize, AppError> {
        self.count_deliveries("pending")
    }

    /// Messages given up since the last retention cleanup reached them.
    pub(crate) fn count_given_up(&self) -> Result<usize, AppError> {
        self.count_deliveries("failed")
    }

    /// Seconds from `at` to `now`.
    pub(crate) fn secs_between(&self, at: &str, now: &str) -> Result<i64, AppError> {
        let (at, now) = (
            normalize_utc(&self.conn, at)?,
            normalize_utc(&self.conn, now)?,
        );
        self.conn
            .query_row(
                "SELECT CAST(strftime('%s', ?2) AS INTEGER) - CAST(strftime('%s', ?1) AS INTEGER)",
                params![at, now],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    fn count_deliveries(&self, state: &str) -> Result<usize, AppError> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM deliveries WHERE state = ?1",
                params![state],
                |row| row.get::<_, i64>(0),
            )
            .map(|count| count as usize)
            .map_err(map_sqlite_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-11-25T01:02:03Z";

    fn delivery(message_id: &str, key: &str, takes_replies: bool) -> NewDelivery {
        NewDelivery {
            message_id: message_id.to_owned(),
            channel_id: "c1".to_owned(),
            guild_id: "g1".to_owned(),
            conversation_key: key.to_owned(),
            judgement: "{}".to_owned(),
            takes_replies,
        }
    }

    #[test]
    fn a_message_is_accepted_once_even_after_it_arrived() {
        let store = AskStore::open_in_memory().unwrap();
        assert!(
            store
                .accept_delivery(&delivery("9", "9", true), NOW)
                .unwrap()
        );
        assert!(
            !store
                .accept_delivery(&delivery("9", "9", true), NOW)
                .unwrap()
        );
        store.end_delivery("9", DeliveryEnd::Delivered).unwrap();
        assert!(
            !store
                .accept_delivery(&delivery("9", "9", true), NOW)
                .unwrap()
        );
        assert_eq!(store.count_undelivered().unwrap(), 0);
    }

    #[test]
    fn pending_messages_come_back_in_writing_order_with_their_age() {
        let store = AskStore::open_in_memory().unwrap();
        for id in ["10", "9", "11"] {
            store.accept_delivery(&delivery(id, id, true), NOW).unwrap();
        }
        store.end_delivery("11", DeliveryEnd::Failed).unwrap();

        let pending = store.pending_deliveries("2026-11-25T01:03:03Z").unwrap();

        let ids: Vec<_> = pending.iter().map(|p| p.message_id.as_str()).collect();
        assert_eq!(ids, ["9", "10"]);
        assert_eq!(pending[0].age_secs, 60);
    }

    #[test]
    fn newer_message_counts_once_it_arrived_in_the_conversation_or_its_chat() {
        let store = AskStore::open_in_memory().unwrap();
        store.set_thread_chat("q2", "chat-a", NOW).unwrap();
        for (id, key) in [("8", "q1"), ("10", "q1"), ("11", "q2"), ("12", "q3")] {
            store
                .accept_delivery(&delivery(id, key, true), NOW)
                .unwrap();
        }
        let overtaken =
            |id: &str, key: &str, chat| !store.newer_arrived(id, key, chat).unwrap().is_empty();
        assert!(!overtaken("9", "q1", Some("chat-a")));

        store.end_delivery("11", DeliveryEnd::Delivered).unwrap();
        assert!(overtaken("9", "q1", Some("chat-a")));
        assert!(!overtaken("9", "q1", Some("chat-b")));
        assert!(!overtaken("9", "q1", None));
        assert!(!overtaken("11", "q1", Some("chat-a")));

        store.end_delivery("10", DeliveryEnd::Delivered).unwrap();
        assert!(overtaken("9", "q1", None));
        assert!(!overtaken("10", "q1", None));
    }

    #[test]
    fn conversation_is_undelivered_until_its_message_arrives() {
        let store = AskStore::open_in_memory().unwrap();
        store
            .accept_delivery(&delivery("9", "t1", true), NOW)
            .unwrap();
        store
            .accept_delivery(&delivery("10", "q1", false), NOW)
            .unwrap();

        for (id, expected) in [("9", true), ("t1", true), ("10", false), ("other", false)] {
            assert_eq!(
                store.is_undelivered_conversation(id).unwrap(),
                expected,
                "{id}"
            );
        }
        store.end_delivery("9", DeliveryEnd::Failed).unwrap();
        assert!(store.is_undelivered_conversation("9").unwrap());
        store.end_delivery("9", DeliveryEnd::Delivered).unwrap();
        assert!(!store.is_undelivered_conversation("9").unwrap());
    }

    #[test]
    fn cleanup_forgets_old_messages_but_not_owed_ones() {
        let store = AskStore::open_in_memory().unwrap();
        for id in ["9", "10"] {
            store.accept_delivery(&delivery(id, id, true), NOW).unwrap();
        }
        store.end_delivery("9", DeliveryEnd::Delivered).unwrap();

        store.cleanup(30, "2027-01-25T00:00:00Z").unwrap();

        assert!(
            store
                .accept_delivery(&delivery("9", "9", true), NOW)
                .unwrap()
        );
        assert!(
            !store
                .accept_delivery(&delivery("10", "10", true), NOW)
                .unwrap()
        );
    }
}
