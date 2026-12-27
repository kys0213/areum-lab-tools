//! How far the daemon has seen what people write, and the channels and threads
//! it still has to read because messages were written while it was not
//! connected. Holds ids only.

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::common::error::AppError;

use super::{AskStore, map_sqlite_err};

/// v8 DDL. `newest_seen` has one row; nothing before its `first_id` was missed.
pub(super) const CREATE_MISSED_SQL: &str = "CREATE TABLE IF NOT EXISTS newest_seen (
    only_row INTEGER PRIMARY KEY CHECK (only_row = 1),
    message_id TEXT NOT NULL,
    first_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS missed_places (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id TEXT NOT NULL UNIQUE,
    guild_id TEXT NOT NULL,
    parent_id TEXT,
    after_id TEXT NOT NULL
)";

/// A channel or thread with messages after `after_id` nobody has read yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MissedPlace {
    pub(crate) channel_id: String,
    pub(crate) guild_id: String,
    pub(crate) parent_id: Option<String>,
    pub(crate) after_id: String,
}

impl AskStore {
    pub(crate) fn newest_seen(&self) -> Result<Option<String>, AppError> {
        self.conn
            .query_row("SELECT message_id FROM newest_seen", [], |row| row.get(0))
            .optional()
            .map_err(map_sqlite_err)
    }

    /// The first id [`Self::set_newest_seen`] was given.
    pub(crate) fn first_seen(&self) -> Result<Option<String>, AppError> {
        self.conn
            .query_row("SELECT first_id FROM newest_seen", [], |row| row.get(0))
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Forgets how far messages were seen and what is left to read.
    pub(crate) fn forget_seen(&self) -> Result<(), AppError> {
        let tx = self.conn.unchecked_transaction().map_err(map_sqlite_err)?;
        tx.execute_batch("DELETE FROM newest_seen; DELETE FROM missed_places")
            .map_err(map_sqlite_err)?;
        tx.commit().map_err(map_sqlite_err)
    }

    /// Never goes back to an older message.
    pub(crate) fn set_newest_seen(&self, message_id: &str) -> Result<(), AppError> {
        self.conn
            .execute(
                "INSERT INTO newest_seen (only_row, message_id, first_id) VALUES (1, ?1, ?1)
                 ON CONFLICT(only_row) DO UPDATE SET message_id = excluded.message_id
                 WHERE (length(message_id), message_id)
                    < (length(excluded.message_id), excluded.message_id)",
                params![message_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    /// Adds `places` to what is left to read, in this order. One that is still
    /// left from before keeps its older `after_id`.
    pub(crate) fn add_missed_places(&self, places: &[MissedPlace]) -> Result<(), AppError> {
        let tx = self.conn.unchecked_transaction().map_err(map_sqlite_err)?;
        insert_last(&tx, places)?;
        tx.commit().map_err(map_sqlite_err)
    }

    /// Puts `channel_id` behind everything else, and its threads behind it.
    pub(crate) fn put_missed_place_last(&self, channel_id: &str) -> Result<(), AppError> {
        let tx = self.conn.unchecked_transaction().map_err(map_sqlite_err)?;
        let places = tx
            .prepare(&format!(
                "SELECT {PLACE_COLUMNS} FROM missed_places
                 WHERE ?1 IN (channel_id, parent_id)
                 ORDER BY channel_id != ?1, position"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map(params![channel_id], missed_place)?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(map_sqlite_err)?;
        tx.execute(
            "DELETE FROM missed_places WHERE ?1 IN (channel_id, parent_id)",
            params![channel_id],
        )
        .map_err(map_sqlite_err)?;
        insert_last(&tx, &places)?;
        tx.commit().map_err(map_sqlite_err)
    }

    pub(crate) fn next_missed_place(&self) -> Result<Option<MissedPlace>, AppError> {
        self.conn
            .query_row(
                &format!("SELECT {PLACE_COLUMNS} FROM missed_places ORDER BY position LIMIT 1"),
                [],
                missed_place,
            )
            .optional()
            .map_err(map_sqlite_err)
    }

    /// Everything in `channel_id` up to `message_id` was read.
    pub(crate) fn read_missed_up_to(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<(), AppError> {
        self.conn
            .execute(
                "UPDATE missed_places SET after_id = ?2 WHERE channel_id = ?1",
                params![channel_id, message_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }

    pub(crate) fn finish_missed_place(&self, channel_id: &str) -> Result<(), AppError> {
        self.conn
            .execute(
                "DELETE FROM missed_places WHERE channel_id = ?1",
                params![channel_id],
            )
            .map_err(map_sqlite_err)?;
        Ok(())
    }
}

const PLACE_COLUMNS: &str = "channel_id, guild_id, parent_id, after_id";

fn missed_place(row: &Row<'_>) -> rusqlite::Result<MissedPlace> {
    Ok(MissedPlace {
        channel_id: row.get(0)?,
        guild_id: row.get(1)?,
        parent_id: row.get(2)?,
        after_id: row.get(3)?,
    })
}

fn insert_last(conn: &Connection, places: &[MissedPlace]) -> Result<(), AppError> {
    for place in places {
        conn.execute(
            &format!(
                "INSERT INTO missed_places ({PLACE_COLUMNS}) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(channel_id) DO NOTHING"
            ),
            params![
                place.channel_id,
                place.guild_id,
                place.parent_id,
                place.after_id
            ],
        )
        .map_err(map_sqlite_err)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(channel_id: &str, after_id: &str) -> MissedPlace {
        MissedPlace {
            channel_id: channel_id.to_owned(),
            guild_id: "g1".to_owned(),
            parent_id: None,
            after_id: after_id.to_owned(),
        }
    }

    #[test]
    fn newest_seen_only_moves_forward() {
        let store = AskStore::open_in_memory().unwrap();
        assert_eq!(store.newest_seen().unwrap(), None);
        for (seen, newest) in [("99", "99"), ("100", "100"), ("99", "100"), ("101", "101")] {
            store.set_newest_seen(seen).unwrap();
            assert_eq!(store.newest_seen().unwrap().as_deref(), Some(newest));
        }
    }

    #[test]
    fn first_seen_stays_until_everything_is_forgotten() {
        let store = AskStore::open_in_memory().unwrap();
        store.add_missed_places(&[place("c1", "10")]).unwrap();
        for seen in ["100", "101", "99"] {
            store.set_newest_seen(seen).unwrap();
            assert_eq!(store.first_seen().unwrap().as_deref(), Some("100"));
        }

        store.forget_seen().unwrap();

        assert_eq!(store.newest_seen().unwrap(), None);
        assert_eq!(store.first_seen().unwrap(), None);
        assert_eq!(store.next_missed_place().unwrap(), None);
    }

    #[test]
    fn channel_put_last_takes_its_threads_along() {
        let thread = |id: &str, parent: &str| MissedPlace {
            parent_id: Some(parent.to_owned()),
            ..place(id, "10")
        };
        let store = AskStore::open_in_memory().unwrap();
        store
            .add_missed_places(&[
                thread("t1", "c1"),
                place("c1", "10"),
                place("c2", "10"),
                thread("t2", "c1"),
                thread("t3", "c2"),
            ])
            .unwrap();

        store.put_missed_place_last("c1").unwrap();

        let mut order = Vec::new();
        while let Some(next) = store.next_missed_place().unwrap() {
            store.finish_missed_place(&next.channel_id).unwrap();
            order.push(next.channel_id);
        }
        assert_eq!(order, ["c2", "t3", "c1", "t1", "t2"]);
    }

    #[test]
    fn places_are_read_in_order_and_a_second_gap_does_not_skip_the_first() {
        let store = AskStore::open_in_memory().unwrap();
        store
            .add_missed_places(&[place("c2", "10"), place("c1", "10")])
            .unwrap();
        store.read_missed_up_to("c2", "15").unwrap();
        store
            .add_missed_places(&[place("c2", "50"), place("c3", "50")])
            .unwrap();

        for expected in [place("c2", "15"), place("c1", "10"), place("c3", "50")] {
            let next = store.next_missed_place().unwrap().unwrap();
            assert_eq!(next, expected);
            store.finish_missed_place(&next.channel_id).unwrap();
        }
        assert_eq!(store.next_missed_place().unwrap(), None);
    }
}
