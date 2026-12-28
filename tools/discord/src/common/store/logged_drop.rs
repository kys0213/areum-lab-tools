//! The dropped messages the daemon's log already names, so that one read again
//! is not logged again for the same reason. Holds ids only.

use std::time::Duration;

use rusqlite::params;

use crate::common::error::AppError;

use super::{AskStore, BUSY_TIMEOUT, map_sqlite_err};

/// v9 DDL.
pub(super) const CREATE_LOGGED_DROPS_SQL: &str = "CREATE TABLE IF NOT EXISTS logged_drops (
    position INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    UNIQUE (message_id, reason)
)";

/// The daemon's event loop stands still meanwhile, and the record is worth less
/// than that.
const BUSY_WAIT: Duration = Duration::from_millis(50);

/// The most drops kept, under ten megabytes. Missed messages are read again for up
/// to a day, so this covers a day with more than one dropped message a second.
const MAX_LOGGED_DROPS: i64 = 100_000;

impl AskStore {
    pub(crate) fn is_drop_logged(&self, message_id: &str, reason: &str) -> Result<bool, AppError> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM logged_drops WHERE message_id = ?1 AND reason = ?2)",
                params![message_id, reason],
                |row| row.get(0),
            )
            .map_err(map_sqlite_err)
    }

    /// Forgets the oldest ones when there are too many.
    pub(crate) fn record_logged_drop(
        &self,
        message_id: &str,
        reason: &str,
    ) -> Result<(), AppError> {
        self.conn.busy_timeout(BUSY_WAIT).map_err(map_sqlite_err)?;
        let recorded = self.keep_logged_drops(message_id, reason, MAX_LOGGED_DROPS);
        self.conn
            .busy_timeout(BUSY_TIMEOUT)
            .map_err(map_sqlite_err)?;
        recorded
    }

    fn keep_logged_drops(&self, message_id: &str, reason: &str, max: i64) -> Result<(), AppError> {
        self.atomically(|store| {
            store
                .conn
                .execute(
                    "INSERT INTO logged_drops (message_id, reason) VALUES (?1, ?2)
                     ON CONFLICT(message_id, reason) DO NOTHING",
                    params![message_id, reason],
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
            store.keep_logged_drops(id, "bot", 3).unwrap();
        }
        let kept = ["1", "2", "3", "4", "5"].map(|id| store.is_drop_logged(id, "bot").unwrap());
        assert_eq!(kept, [false, false, true, true, true]);
        assert!(!store.is_drop_logged("5", "system").unwrap());
    }

    #[test]
    fn locked_database_is_waited_for_only_briefly() {
        let dir = std::env::temp_dir().join(format!("areum-discord-drops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = AskStore::open(&dir.join("discord.db")).unwrap();
        let other = rusqlite::Connection::open(dir.join("discord.db")).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = std::time::Instant::now();
        store.record_logged_drop("1", "bot").unwrap_err();
        assert!(started.elapsed() < BUSY_TIMEOUT / 5);
        other.execute_batch("COMMIT").unwrap();

        store.record_logged_drop("1", "bot").unwrap();
        assert!(store.is_drop_logged("1", "bot").unwrap());
        let wait: u128 = store
            .conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
            .map(|ms| ms.try_into().unwrap())
            .unwrap();
        assert_eq!(wait, BUSY_TIMEOUT.as_millis());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
