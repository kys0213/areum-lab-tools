//! The dropped messages the daemon's log already names, so that one read again
//! is not logged again. Holds ids only.

use rusqlite::params;

use crate::common::error::AppError;

use super::{AskStore, map_sqlite_err};

/// v9 DDL.
pub(super) const CREATE_LOGGED_DROPS_SQL: &str = "CREATE TABLE IF NOT EXISTS logged_drops (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id TEXT NOT NULL UNIQUE
)";

/// The most ids kept, a few megabytes. Missed messages are read again for up
/// to a day, so this covers a day with more than one dropped message a second.
const MAX_LOGGED_DROPS: i64 = 100_000;

impl AskStore {
    pub(crate) fn is_drop_logged(&self, message_id: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM logged_drops WHERE message_id = ?1)",
                params![message_id],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// Forgets the oldest ones when there are too many.
    pub(crate) fn record_logged_drop(&self, message_id: &str) -> Result<(), AppError> {
        self.record_logged_drop_of(message_id, MAX_LOGGED_DROPS)
    }

    fn record_logged_drop_of(&self, message_id: &str, max: i64) -> Result<(), AppError> {
        self.atomically(|store| {
            store
                .conn
                .execute(
                    "INSERT INTO logged_drops (message_id) VALUES (?1)
                     ON CONFLICT(message_id) DO NOTHING",
                    params![message_id],
                )
                .map_err(map_sqlite_err)?;
            store
                .conn
                .execute(
                    "DELETE FROM logged_drops
                     WHERE position <= (SELECT MAX(position) FROM logged_drops) - ?1",
                    params![max],
                )
                .map_err(map_sqlite_err)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_newest_ids_are_kept() {
        let store = AskStore::open_in_memory().unwrap();
        for id in ["1", "2", "2", "3", "4", "5"] {
            store.record_logged_drop_of(id, 3).unwrap();
        }
        let kept = ["1", "2", "3", "4", "5"].map(|id| store.is_drop_logged(id).unwrap());
        assert_eq!(kept, [false, false, true, true, true]);
    }
}
