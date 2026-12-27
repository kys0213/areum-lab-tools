use std::path::PathBuf;

use super::*;

fn sample_ask(ask_id: &str, timeout_at: &str) -> NewAsk {
    NewAsk {
        ask_id: ask_id.to_owned(),
        channel_id: "chan-1".to_owned(),
        question: "proceed?".to_owned(),
        options: vec!["yes".to_owned(), "no".to_owned()],
        allow_text: true,
        allowed_users: vec![],
        multi_select: false,
        created_at: "2024-01-01T00:00:00Z".to_owned(),
        timeout_at: timeout_at.to_owned(),
    }
}

/// Unique, not-yet-existing directory under the OS temp dir so file-backed
/// tests exercise the real "create parent dir" path without clobbering each
/// other or leftover runs.
fn unique_store_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "areum-discord-store-test-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn insert_then_get_roundtrips_all_fields() {
    let store = AskStore::open_in_memory().unwrap();
    let ask = sample_ask("ask-1", "2024-01-01T01:00:00Z");
    store.insert_ask(ask.clone()).unwrap();

    let record = store.get_ask("ask-1").unwrap().expect("ask should exist");
    assert_eq!(record.ask_id, "ask-1");
    assert_eq!(record.channel_id, "chan-1");
    assert_eq!(record.question, "proceed?");
    assert_eq!(record.options, vec!["yes".to_owned(), "no".to_owned()]);
    assert!(record.allow_text);
    assert_eq!(record.status, AskStatus::Pending);
    assert_eq!(record.kind, None);
    assert_eq!(record.value, None);
    assert_eq!(record.answered_by, None);
    assert_eq!(record.created_at, "2024-01-01T00:00:00Z");
    assert_eq!(record.timeout_at, "2024-01-01T01:00:00Z");
    assert_eq!(record.answered_at, None);
}

#[test]
fn get_ask_missing_returns_none() {
    let store = AskStore::open_in_memory().unwrap();
    assert!(store.get_ask("does-not-exist").unwrap().is_none());
}

#[test]
fn count_pending_counts_only_pending_asks() {
    let store = AskStore::open_in_memory().unwrap();
    assert_eq!(store.count_pending().unwrap(), 0);

    store
        .insert_ask(sample_ask("a", "2024-01-01T01:00:00Z"))
        .unwrap();
    store
        .insert_ask(sample_ask("b", "2024-01-01T01:00:00Z"))
        .unwrap();
    assert_eq!(store.count_pending().unwrap(), 2);

    // Resolving one drops it from the pending count.
    assert!(
        store
            .try_answer("a", "choice", "yes", "user1", "2024-01-01T00:00:10Z")
            .unwrap()
    );
    assert_eq!(store.count_pending().unwrap(), 1);
}

#[test]
fn options_json_roundtrips_through_insert_and_get() {
    let store = AskStore::open_in_memory().unwrap();
    let mut ask = sample_ask("ask-opts", "2024-01-01T01:00:00Z");
    ask.options = vec!["a,b".to_owned(), "\"quoted\"".to_owned(), "한글".to_owned()];
    store.insert_ask(ask.clone()).unwrap();

    let record = store.get_ask("ask-opts").unwrap().unwrap();
    assert_eq!(record.options, ask.options);
}

#[test]
fn try_answer_transitions_pending_to_answered() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("ask-2", "2024-01-01T01:00:00Z"))
        .unwrap();

    let accepted = store
        .try_answer("ask-2", "choice", "yes", "user-1", "2024-01-01T00:30:00Z")
        .unwrap();
    assert!(accepted);

    let record = store.get_ask("ask-2").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::Answered);
    assert_eq!(record.kind.as_deref(), Some("choice"));
    assert_eq!(record.value.as_deref(), Some("yes"));
    assert_eq!(record.answered_by.as_deref(), Some("user-1"));
    assert_eq!(record.answered_at.as_deref(), Some("2024-01-01T00:30:00Z"));
}

#[test]
fn try_answer_rejects_second_response_after_first_wins() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("ask-3", "2024-01-01T01:00:00Z"))
        .unwrap();

    let first = store
        .try_answer("ask-3", "choice", "yes", "user-1", "2024-01-01T00:10:00Z")
        .unwrap();
    let second = store
        .try_answer("ask-3", "choice", "no", "user-2", "2024-01-01T00:20:00Z")
        .unwrap();

    assert!(first);
    assert!(!second);

    // The first response wins — the second must not clobber its fields.
    let record = store.get_ask("ask-3").unwrap().unwrap();
    assert_eq!(record.value.as_deref(), Some("yes"));
    assert_eq!(record.answered_by.as_deref(), Some("user-1"));
}

#[test]
fn try_timeout_transitions_pending_to_timed_out() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("ask-4", "2024-01-01T01:00:00Z"))
        .unwrap();

    assert!(store.try_timeout("ask-4").unwrap());
    assert_eq!(
        store.get_ask("ask-4").unwrap().unwrap().status,
        AskStatus::TimedOut
    );
}

#[test]
fn try_timeout_is_false_once_already_answered() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("ask-5", "2024-01-01T01:00:00Z"))
        .unwrap();
    store
        .try_answer("ask-5", "choice", "yes", "user-1", "2024-01-01T00:10:00Z")
        .unwrap();

    assert!(!store.try_timeout("ask-5").unwrap());
    assert_eq!(
        store.get_ask("ask-5").unwrap().unwrap().status,
        AskStatus::Answered
    );
}

#[test]
fn expire_due_transitions_only_overdue_pending_asks() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("overdue-pending", "2024-01-01T00:00:00Z"))
        .unwrap();
    store
        .insert_ask(sample_ask("future-pending", "2024-06-01T00:00:00Z"))
        .unwrap();
    store
        .insert_ask(sample_ask("overdue-answered", "2024-01-01T00:00:00Z"))
        .unwrap();
    store
        .try_answer(
            "overdue-answered",
            "choice",
            "yes",
            "user-1",
            "2023-12-31T23:59:00Z",
        )
        .unwrap();

    let expired = store.expire_due("2024-03-01T00:00:00Z").unwrap();

    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].ask_id, "overdue-pending");
    assert_eq!(expired[0].status, AskStatus::TimedOut);

    assert_eq!(
        store.get_ask("future-pending").unwrap().unwrap().status,
        AskStatus::Pending
    );
    assert_eq!(
        store.get_ask("overdue-answered").unwrap().unwrap().status,
        AskStatus::Answered
    );
}

#[test]
fn cleanup_deletes_resolved_rows_past_retention_and_keeps_recent_ones() {
    let store = AskStore::open_in_memory().unwrap();
    let mut old_answered = sample_ask("old-answered", "2024-01-01T01:00:00Z");
    old_answered.created_at = "2024-01-01T00:00:00Z".to_owned();
    store.insert_ask(old_answered).unwrap();
    store
        .try_answer(
            "old-answered",
            "choice",
            "yes",
            "user-1",
            "2024-01-01T00:30:00Z",
        )
        .unwrap();

    let mut old_timed_out = sample_ask("old-timed-out", "2024-01-01T01:00:00Z");
    old_timed_out.created_at = "2024-01-01T00:00:00Z".to_owned();
    store.insert_ask(old_timed_out).unwrap();
    store.try_timeout("old-timed-out").unwrap();

    let mut recent = sample_ask("recent-answered", "2024-01-30T01:00:00Z");
    recent.created_at = "2024-01-30T00:00:00Z".to_owned();
    store.insert_ask(recent).unwrap();
    store
        .try_answer(
            "recent-answered",
            "choice",
            "yes",
            "user-1",
            "2024-01-30T00:30:00Z",
        )
        .unwrap();

    // retention_days=30, now=2024-02-01 -> cutoff=2024-01-02.
    // Both resolved rows created 2024-01-01 are past the cutoff and get
    // deleted; the recent resolved row is kept.
    let deleted = store.cleanup(30, "2024-02-01T00:00:00Z").unwrap();

    assert_eq!(deleted, 2);
    assert!(store.get_ask("old-answered").unwrap().is_none());
    assert!(store.get_ask("old-timed-out").unwrap().is_none());
    assert!(store.get_ask("recent-answered").unwrap().is_some());
}

#[test]
fn open_creates_wal_file_for_file_backed_db() {
    let dir = unique_store_dir("wal");
    let db_path = dir.join("discord.db");

    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("wal-ask", "2024-01-01T01:00:00Z"))
        .unwrap();

    let wal_path = dir.join("discord.db-wal");
    assert!(
        wal_path.exists(),
        "expected WAL file at {}",
        wal_path.display()
    );

    drop(store);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn reopening_existing_file_db_is_idempotent() {
    let dir = unique_store_dir("reopen");
    let db_path = dir.join("discord.db");

    {
        let store = AskStore::open(&db_path).unwrap();
        store
            .insert_ask(sample_ask("persisted", "2024-01-01T01:00:00Z"))
            .unwrap();
    }

    // Re-running migrate() against an already-migrated file must not error —
    // if it tried `CREATE TABLE asks` again (no `IF NOT EXISTS`), this
    // `.unwrap()` would panic on "table asks already exists".
    let store = AskStore::open(&db_path).unwrap();
    assert!(store.get_ask("persisted").unwrap().is_some());

    drop(store);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn open_sets_busy_timeout_for_file_backed_db() {
    let dir = unique_store_dir("busy-timeout");
    let db_path = dir.join("discord.db");

    let store = AskStore::open(&db_path).unwrap();
    let timeout_ms: i64 = store
        .conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .unwrap();
    assert_eq!(timeout_ms, 5_000);

    drop(store);
    std::fs::remove_dir_all(&dir).ok();
}

/// The real deployment shape: the CLI process and the daemon process each
/// hold their own `Connection` to the same on-disk file. This is the
/// scenario every other test (all in-memory or single-connection) misses —
/// a single `Connection` can't exercise cross-process visibility or the
/// `WHERE status = 'pending'` race guard for real.
#[test]
fn two_connections_see_each_others_inserts() {
    let dir = unique_store_dir("two-conn-insert");
    let db_path = dir.join("discord.db");

    let store_a = AskStore::open(&db_path).unwrap();
    store_a
        .insert_ask(sample_ask("cross-conn", "2024-01-01T01:00:00Z"))
        .unwrap();

    let store_b = AskStore::open(&db_path).unwrap();
    let record = store_b.get_ask("cross-conn").unwrap();
    assert!(
        record.is_some(),
        "insert via store_a's connection should be visible through store_b's separate connection"
    );

    drop(store_a);
    drop(store_b);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn two_connections_racing_try_answer_exactly_one_wins() {
    let dir = unique_store_dir("two-conn-race");
    let db_path = dir.join("discord.db");

    let setup = AskStore::open(&db_path).unwrap();
    setup
        .insert_ask(sample_ask("race-ask", "2024-01-01T01:00:00Z"))
        .unwrap();
    drop(setup);

    let path_a = db_path.clone();
    let path_b = db_path.clone();

    let handle_a = std::thread::spawn(move || {
        let store = AskStore::open(&path_a).unwrap();
        store
            .try_answer(
                "race-ask",
                "choice",
                "yes",
                "user-a",
                "2024-01-01T00:10:00Z",
            )
            .unwrap()
    });
    let handle_b = std::thread::spawn(move || {
        let store = AskStore::open(&path_b).unwrap();
        store
            .try_answer("race-ask", "choice", "no", "user-b", "2024-01-01T00:10:01Z")
            .unwrap()
    });

    let a_won = handle_a.join().unwrap();
    let b_won = handle_b.join().unwrap();

    assert_ne!(
        a_won, b_won,
        "exactly one of the two independent connections must win the race"
    );

    let verify = AskStore::open(&db_path).unwrap();
    let record = verify.get_ask("race-ask").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::Answered);
    let expected_winner = if a_won { "user-a" } else { "user-b" };
    assert_eq!(record.answered_by.as_deref(), Some(expected_winner));

    drop(verify);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn try_answer_is_false_once_already_timed_out() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("ask-6", "2024-01-01T01:00:00Z"))
        .unwrap();
    assert!(store.try_timeout("ask-6").unwrap());

    let accepted = store
        .try_answer("ask-6", "choice", "yes", "user-1", "2024-01-01T00:10:00Z")
        .unwrap();
    assert!(!accepted);

    let record = store.get_ask("ask-6").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::TimedOut);
    assert_eq!(record.value, None);
    assert_eq!(record.answered_by, None);
}

#[test]
fn expire_due_includes_boundary_timeout_equal_to_now() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("boundary-ask", "2024-03-01T00:00:00Z"))
        .unwrap();

    // expire_due uses `timeout_at <= now`; timeout_at == now must expire.
    let expired = store.expire_due("2024-03-01T00:00:00Z").unwrap();

    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].ask_id, "boundary-ask");
    assert_eq!(expired[0].status, AskStatus::TimedOut);
}

#[test]
fn cleanup_keeps_row_exactly_at_cutoff_boundary() {
    let store = AskStore::open_in_memory().unwrap();
    let mut boundary = sample_ask("boundary-ask", "2024-01-02T01:00:00Z");
    boundary.created_at = "2024-01-02T00:00:00Z".to_owned();
    store.insert_ask(boundary).unwrap();
    // Resolve the row so the boundary check exercises the strict `<`
    // comparison, not the pending-row guard.
    store
        .try_answer(
            "boundary-ask",
            "choice",
            "yes",
            "user-1",
            "2024-01-02T00:30:00Z",
        )
        .unwrap();

    // retention_days=30, now=2024-02-01 -> cutoff=2024-01-02T00:00:00Z exactly.
    // cleanup's condition is strict `<`, so a row created exactly at the
    // cutoff must be kept, not deleted.
    let deleted = store.cleanup(30, "2024-02-01T00:00:00Z").unwrap();

    assert_eq!(deleted, 0);
    assert!(store.get_ask("boundary-ask").unwrap().is_some());
}

/// Retention must never delete a question that is still awaiting its answer
/// — an unresolved ask silently vanishing is data loss, however old it is.
/// Only resolved (answered/timed_out) rows age out.
#[test]
fn cleanup_preserves_pending_rows_regardless_of_age() {
    let store = AskStore::open_in_memory().unwrap();
    let mut old_pending = sample_ask("old-pending", "2024-01-01T01:00:00Z");
    old_pending.created_at = "2024-01-01T00:00:00Z".to_owned();
    store.insert_ask(old_pending).unwrap();

    let deleted = store.cleanup(30, "2024-02-01T00:00:00Z").unwrap();

    assert_eq!(deleted, 0);
    assert!(store.get_ask("old-pending").unwrap().is_some());
}

/// The schema itself must reject an unknown status at write time — the
/// CHECK constraint is the DB-level guarantee that no writer (this module
/// or any future raw-SQL path) can store a status outside the contract.
#[test]
fn schema_check_rejects_unknown_status_at_write_time() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("guarded", "2024-01-01T01:00:00Z"))
        .unwrap();

    let err = store
        .conn
        .execute(
            "UPDATE asks SET status = 'bogus' WHERE ask_id = ?1",
            params!["guarded"],
        )
        .expect_err("CHECK constraint must reject an out-of-contract status");
    assert!(
        err.to_string().contains("CHECK"),
        "expected CHECK constraint violation, got: {err}"
    );

    // The row is untouched by the rejected write.
    let record = store.get_ask("guarded").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::Pending);
}

#[test]
fn schema_check_rejects_invalid_options_json_at_write_time() {
    let store = AskStore::open_in_memory().unwrap();

    let err = store
        .conn
        .execute(
            "INSERT INTO asks (
                ask_id, channel_id, question, options, allow_text,
                status, created_at, timeout_at
             ) VALUES ('bad-json', 'c', 'q', 'not json', 1,
                'pending', '2024-01-01T00:00:00Z', '2024-01-01T01:00:00Z')",
            [],
        )
        .expect_err("CHECK constraint must reject non-JSON options");
    assert!(
        err.to_string().contains("CHECK"),
        "expected CHECK constraint violation, got: {err}"
    );
}

/// The Rust-side read defense stays even though the CHECK constraint now
/// blocks SQL-level injection of a bad status: a DB file written by a
/// different (older/foreign) binary bypasses this process's schema
/// expectations, so decoding still fails fast instead of defaulting.
#[test]
fn ask_status_from_sql_errors_on_unknown_status_instead_of_defaulting() {
    let result = AskStatus::column_result(ValueRef::Text(b"bogus"));
    let err = result.expect_err("unknown status must fail decoding, not default");
    assert!(
        err.to_string().contains("unknown ask status"),
        "expected fail-fast status error, got: {err}"
    );
}

/// Reproduces a crash between the asks DDL and the schema_version stamp:
/// the table exists but the version row was never written. open() must
/// recover (treat the DDL as already applied and stamp the version), not
/// fail forever on "table asks already exists".
#[test]
fn open_recovers_from_migration_crash_between_ddl_and_version_stamp() {
    let dir = unique_store_dir("partial-migration");
    let db_path = dir.join("discord.db");
    std::fs::create_dir_all(&dir).unwrap();

    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")
        .unwrap();
    conn.execute_batch(CREATE_ASKS_SQL).unwrap();
    drop(conn);

    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("recovered", "2024-01-01T01:00:00Z"))
        .unwrap();
    assert!(store.get_ask("recovered").unwrap().is_some());

    drop(store);
    std::fs::remove_dir_all(&dir).ok();
}

/// Two processes racing the very first open of the same file: BEGIN
/// IMMEDIATE serializes the migrations, so the loser waits (busy_timeout)
/// and then skips the already-applied migration instead of erroring.
#[test]
fn concurrent_first_open_of_same_file_both_succeed() {
    let dir = unique_store_dir("concurrent-open");
    let db_path = dir.join("discord.db");

    let path_a = db_path.clone();
    let path_b = db_path.clone();
    let handle_a = std::thread::spawn(move || AskStore::open(&path_a).map(|_| ()));
    let handle_b = std::thread::spawn(move || AskStore::open(&path_b).map(|_| ()));

    handle_a.join().unwrap().expect("first opener must succeed");
    handle_b
        .join()
        .unwrap()
        .expect("second opener must succeed");

    std::fs::remove_dir_all(&dir).ok();
}

/// The click's connection commits first: a subsequent expire sweep (its own
/// connection, after the timeout has passed) must not touch an ask the click
/// already resolved — `expire_due`'s `WHERE status = 'pending'` guard is the
/// same one `try_answer` relies on, so a resolved row is simply excluded.
#[test]
fn click_win_leaves_ask_untouched_by_later_expire_sweep() {
    let dir = unique_store_dir("click-then-expire");
    let db_path = dir.join("discord.db");

    let setup = AskStore::open(&db_path).unwrap();
    setup
        .insert_ask(sample_ask("race-click-first", "2024-01-01T00:00:00Z"))
        .unwrap();
    drop(setup);

    let clicker = AskStore::open(&db_path).unwrap();
    assert!(
        clicker
            .try_answer(
                "race-click-first",
                "choice",
                "yes",
                "user-a",
                "2024-01-01T00:00:01Z",
            )
            .unwrap()
    );
    drop(clicker);

    let sweeper = AskStore::open(&db_path).unwrap();
    let expired = sweeper.expire_due("2024-01-01T01:00:00Z").unwrap();
    assert!(
        expired.is_empty(),
        "expire sweep must not report an ask the click already resolved"
    );

    let record = sweeper.get_ask("race-click-first").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::Answered);
    assert_eq!(record.answered_by.as_deref(), Some("user-a"));

    drop(sweeper);
    std::fs::remove_dir_all(&dir).ok();
}

/// The expire sweep commits first, on its own connection: a click arriving
/// late on a separate connection must lose — `try_answer` sees a row that is
/// no longer `pending` and returns `false` rather than clobbering the
/// timed-out state.
#[test]
fn expire_win_rejects_later_click_on_separate_connection() {
    let dir = unique_store_dir("expire-then-click");
    let db_path = dir.join("discord.db");

    let setup = AskStore::open(&db_path).unwrap();
    setup
        .insert_ask(sample_ask("race-expire-first", "2024-01-01T00:00:00Z"))
        .unwrap();
    drop(setup);

    let sweeper = AskStore::open(&db_path).unwrap();
    let expired = sweeper.expire_due("2024-01-01T01:00:00Z").unwrap();
    assert_eq!(expired.len(), 1);
    drop(sweeper);

    let clicker = AskStore::open(&db_path).unwrap();
    let won = clicker
        .try_answer(
            "race-expire-first",
            "choice",
            "yes",
            "user-a",
            "2024-01-01T01:00:01Z",
        )
        .unwrap();
    assert!(!won, "a click arriving after the expire sweep must lose");

    let record = clicker.get_ask("race-expire-first").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::TimedOut);
    assert_eq!(record.answered_by, None);

    drop(clicker);
    std::fs::remove_dir_all(&dir).ok();
}

/// True concurrent race between a click and the expire sweep on independent
/// connections (not sequenced by the test) — the real shape of the daemon's
/// gateway-callback thread racing its own periodic expire task. Mirrors
/// `two_connections_racing_try_answer_exactly_one_wins`'s pattern for the
/// click-vs-click race, but for click-vs-expire.
#[test]
fn two_connections_racing_click_and_expire_exactly_one_wins() {
    let dir = unique_store_dir("two-conn-click-vs-expire");
    let db_path = dir.join("discord.db");

    let setup = AskStore::open(&db_path).unwrap();
    setup
        .insert_ask(sample_ask("race-concurrent", "2024-01-01T00:00:00Z"))
        .unwrap();
    drop(setup);

    let path_click = db_path.clone();
    let path_expire = db_path.clone();

    let click_handle = std::thread::spawn(move || {
        let store = AskStore::open(&path_click).unwrap();
        store
            .try_answer(
                "race-concurrent",
                "choice",
                "yes",
                "user-a",
                "2024-01-01T01:00:00Z",
            )
            .unwrap()
    });
    let expire_handle = std::thread::spawn(move || {
        let store = AskStore::open(&path_expire).unwrap();
        store.expire_due("2024-01-01T01:00:00Z").unwrap().len()
    });

    let click_won = click_handle.join().unwrap();
    let expired_count = expire_handle.join().unwrap();

    // Exactly one side must have transitioned the row — never both, never
    // neither.
    assert_ne!(
        click_won,
        expired_count == 1,
        "exactly one of the click and the expire sweep must win the race"
    );

    let verify = AskStore::open(&db_path).unwrap();
    let record = verify.get_ask("race-concurrent").unwrap().unwrap();
    if click_won {
        assert_eq!(record.status, AskStatus::Answered);
    } else {
        assert_eq!(record.status, AskStatus::TimedOut);
    }

    drop(verify);
    std::fs::remove_dir_all(&dir).ok();
}

/// Cross-module contract: `now_rfc3339()`'s output must be a shape
/// `normalize_utc` accepts unchanged. The two are tested independently
/// elsewhere (`common::time`'s format tests, this module's offset-normalizing
/// tests); this pins the boundary between them so a format drift in either
/// one is caught here even if each unit's own tests still pass.
#[test]
fn now_rfc3339_roundtrips_unchanged_through_insert_ask() {
    let store = AskStore::open_in_memory().unwrap();
    let now = crate::common::time::now_rfc3339();
    let mut ask = sample_ask("now-roundtrip", &now);
    ask.created_at = now.clone();
    store.insert_ask(ask).unwrap();

    let record = store.get_ask("now-roundtrip").unwrap().unwrap();
    assert_eq!(record.created_at, now);
    assert_eq!(record.timeout_at, now);
}

/// Reviewer-demonstrated miss: timeout_at "2024-01-01T10:00:00+09:00" is
/// 01:00:00Z — already past now=05:00:00Z — but the raw string compares
/// lexicographically greater than now, so an unnormalized store never
/// expires it. Write-boundary normalization makes the string comparison
/// agree with time order.
#[test]
fn expire_due_expires_offset_timeout_that_is_past_in_utc() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("offset-ask", "2024-01-01T10:00:00+09:00"))
        .unwrap();

    let expired = store.expire_due("2024-01-01T05:00:00Z").unwrap();

    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].ask_id, "offset-ask");
    assert_eq!(expired[0].status, AskStatus::TimedOut);
}

#[test]
fn insert_ask_normalizes_offset_timestamps_to_utc() {
    let store = AskStore::open_in_memory().unwrap();
    let mut ask = sample_ask("normalize-me", "2024-01-01T10:00:00+09:00");
    ask.created_at = "2024-01-01T09:30:00+09:00".to_owned();
    store.insert_ask(ask).unwrap();

    let record = store.get_ask("normalize-me").unwrap().unwrap();
    assert_eq!(record.created_at, "2024-01-01T00:30:00Z");
    assert_eq!(record.timeout_at, "2024-01-01T01:00:00Z");
}

#[test]
fn insert_ask_rejects_malformed_timestamp() {
    let store = AskStore::open_in_memory().unwrap();

    let err = store
        .insert_ask(sample_ask("bad-ts", "not-a-timestamp"))
        .expect_err("malformed timeout_at must fail fast, not be stored raw");
    assert_eq!(err.kind, ErrorKind::Internal);
    assert!(store.get_ask("bad-ts").unwrap().is_none());
}

#[test]
fn try_answer_normalizes_offset_answered_at() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("offset-answer", "2024-01-01T01:00:00Z"))
        .unwrap();

    let accepted = store
        .try_answer(
            "offset-answer",
            "choice",
            "yes",
            "user-1",
            "2024-01-01T09:30:00+09:00",
        )
        .unwrap();
    assert!(accepted);

    let record = store.get_ask("offset-answer").unwrap().unwrap();
    assert_eq!(record.answered_at.as_deref(), Some("2024-01-01T00:30:00Z"));
}

#[test]
fn try_answer_rejects_malformed_answered_at() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("bad-answer-ts", "2024-01-01T01:00:00Z"))
        .unwrap();

    let err = store
        .try_answer("bad-answer-ts", "choice", "yes", "user-1", "garbage")
        .expect_err("malformed answered_at must fail fast");
    assert_eq!(err.kind, ErrorKind::Internal);

    // The failed answer must not consume the pending state.
    let record = store.get_ask("bad-answer-ts").unwrap().unwrap();
    assert_eq!(record.status, AskStatus::Pending);
}

#[test]
fn expire_due_rejects_malformed_now() {
    let store = AskStore::open_in_memory().unwrap();
    let err = store
        .expire_due("garbage")
        .expect_err("malformed now must fail fast, not silently expire nothing");
    assert_eq!(err.kind, ErrorKind::Internal);
}

#[test]
fn cleanup_rejects_malformed_now() {
    let store = AskStore::open_in_memory().unwrap();
    let err = store
        .cleanup(30, "garbage")
        .expect_err("malformed now must fail fast, not silently delete nothing");
    assert_eq!(err.kind, ErrorKind::Internal);
}

#[test]
fn allowed_users_and_multi_select_roundtrip() {
    let store = AskStore::open_in_memory().unwrap();
    let mut ask = sample_ask("scoped", "2024-01-01T01:00:00Z");
    ask.allowed_users = vec!["u1".to_owned(), "u2".to_owned()];
    ask.multi_select = true;
    store.insert_ask(ask).unwrap();

    let record = store.get_ask("scoped").unwrap().unwrap();
    assert_eq!(record.allowed_users, vec!["u1".to_owned(), "u2".to_owned()]);
    assert!(record.multi_select);
}

/// A DB written by a binary that only knew schema v1 (no allow-list / multi
/// columns) must open, keep its rows readable with "anyone / single choice"
/// semantics, and accept new-style inserts.
#[test]
fn open_migrates_v1_database_preserving_rows() {
    let dir = unique_store_dir("migrate-v1");
    let db_path = dir.join("discord.db");
    std::fs::create_dir_all(&dir).unwrap();

    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch("CREATE TABLE schema_version (version INTEGER NOT NULL)")
        .unwrap();
    conn.execute_batch(CREATE_ASKS_SQL).unwrap();
    conn.execute_batch("INSERT INTO schema_version (version) VALUES (1)")
        .unwrap();
    conn.execute_batch(
        "INSERT INTO asks (
            ask_id, channel_id, question, options, allow_text,
            status, created_at, timeout_at
         ) VALUES ('old', 'c', 'q', '[\"a\",\"b\"]', 1,
            'pending', '2024-01-01T00:00:00Z', '2024-01-01T01:00:00Z')",
    )
    .unwrap();
    drop(conn);

    let store = AskStore::open(&db_path).unwrap();
    let old = store.get_ask("old").unwrap().unwrap();
    assert!(old.allowed_users.is_empty());
    assert!(!old.multi_select);
    assert_eq!(old.options, vec!["a".to_owned(), "b".to_owned()]);

    let mut fresh = sample_ask("new", "2024-01-01T01:00:00Z");
    fresh.allowed_users = vec!["u1".to_owned()];
    store.insert_ask(fresh).unwrap();
    assert_eq!(
        store.get_ask("new").unwrap().unwrap().allowed_users,
        vec!["u1".to_owned()]
    );

    drop(store);
    // Re-opening a migrated DB is a no-op, not a second ALTER.
    AskStore::open(&db_path).unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

/// Rows of a v4 binary all took plain messages, so they must go on doing so.
#[test]
fn open_migrates_v4_questions_as_still_taking_plain_messages() {
    let dir = unique_store_dir("migrate-v4");
    let db_path = dir.join("discord.db");
    std::fs::create_dir_all(&dir).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    for sql in [
        "CREATE TABLE schema_version (version INTEGER NOT NULL)",
        CREATE_ASKS_SQL,
        MIGRATE_ASKS_V2_SQL,
        thread_chat::CREATE_THREAD_CHATS_SQL,
        channel_listen::CREATE_CHANNEL_LISTENS_SQL,
        "INSERT INTO schema_version (version) VALUES (4)",
        "INSERT INTO thread_chats VALUES ('10', 'chat-a', '2026-12-28T00:00:00Z')",
        "INSERT INTO channel_listens VALUES ('c1', '10', '2026-12-28T12:00:00Z')",
    ] {
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);

    let store = AskStore::open(&db_path).unwrap();

    for (now, expected) in [
        ("2026-12-28T11:00:00Z", Some("10")),
        ("2026-12-28T12:00:00Z", None),
    ] {
        let listened = store.listened_question("c1", now, "99").unwrap();
        assert_eq!(listened.as_deref(), expected);
        let asked = store.open_questions("c1", now, "99").unwrap();
        assert_eq!(asked.len(), usize::from(expected.is_some()));
    }
    assert!(!store.is_joined_thread("10").unwrap());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cleanup_keeps_an_answer_until_its_chat_has_it() {
    let store = AskStore::open_in_memory().unwrap();
    store
        .insert_ask(sample_ask("m1", "2024-02-01T00:00:00Z"))
        .unwrap();
    let now = "2024-01-31T23:00:00Z";
    store.set_answer_chat("m1", "chat-a", now).unwrap();
    let adoption = store.adopt_answer(&NewAnswer {
        ask_id: "m1",
        channel_id: "chan1",
        interaction_id: "900",
        kind: "text",
        value: "yes",
        answered_by: "11",
        answered_at: now,
    });
    assert_eq!(adoption.unwrap(), Adoption::OwedToChat);

    assert_eq!(store.cleanup(30, "2024-02-01T00:00:00Z").unwrap(), 0);
    store.end_delivery("900", DeliveryEnd::Delivered).unwrap();
    assert_eq!(store.cleanup(30, "2024-02-01T00:00:00Z").unwrap(), 1);
}
