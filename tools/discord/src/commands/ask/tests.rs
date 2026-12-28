use std::path::PathBuf;

use super::*;
use crate::commands::testutil::{FakeSleeper, MockDiscordApi, listening_config};
use crate::common::api::{ChannelInfo, SentMessage};
use crate::daemon::handle_interaction;

fn unique_db_path(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "areum-discord-ask-test-{}-{label}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir.join("discord.db")
}

fn sample_request() -> AskCreateRequest {
    AskCreateRequest {
        channel_id: "chan-1".to_owned(),
        question: "proceed?".to_owned(),
        options: vec!["yes".to_owned(), "no".to_owned()],
        allow_text: true,
        allowed_users: vec![],
        multi_select: false,
        timeout_secs: 60,
    }
}

fn sent_message(id: &str, channel_id: &str) -> SentMessage {
    SentMessage {
        id: id.to_owned(),
        channel_id: channel_id.to_owned(),
        timestamp: "2024-01-01T00:00:00Z".to_owned(),
        attachments: vec![],
    }
}

fn daemon_up() -> Result<bool, AppError> {
    Ok(true)
}

// --- ask create ---------------------------------------------------------

#[tokio::test]
async fn create_sends_then_patches_components_then_inserts_pending_ask() {
    let db_path = unique_db_path("create-happy");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("555", "chan-1")));

    let payload = run_ask_create(&api, &db_path, daemon_up, &sample_request(), None)
        .await
        .unwrap();

    match payload {
        Payload::AskCreate(d) => {
            assert_eq!(d.ask_id, "555");
            assert_eq!(d.status, "pending");
            assert_eq!(d.channel_id, "chan-1");
        }
        other => panic!("expected AskCreate, got {other:?}"),
    }

    // Only the question send, no orphan-marker follow-up.
    assert_eq!(api.send_calls.borrow().len(), 1);

    let edits = api.edit_components_calls.borrow();
    assert_eq!(edits.len(), 1);
    let (channel_id, message_id, components) = &edits[0];
    assert_eq!(channel_id, "chan-1");
    assert_eq!(message_id, "555");
    assert_eq!(
        *components,
        serde_json::json!([{
            "type": 1,
            "components": [
                { "type": 2, "style": 1, "label": "yes", "custom_id": "ask:555:opt:0" },
                { "type": 2, "style": 1, "label": "no", "custom_id": "ask:555:opt:1" },
                { "type": 2, "style": 2, "label": "✏️ 직접 입력", "custom_id": "ask:555:text" },
            ]
        }])
    );

    let store = AskStore::open(&db_path).unwrap();
    let record = store.get_ask("555").unwrap().expect("ask must be inserted");
    assert_eq!(record.status, AskStatus::Pending);
    assert_eq!(record.channel_id, "chan-1");
    assert_eq!(record.question, "proceed?");
    assert_eq!(record.options, vec!["yes".to_owned(), "no".to_owned()]);
    assert!(record.allow_text);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn create_omits_text_button_when_allow_text_is_false() {
    let db_path = unique_db_path("create-no-text");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("556", "chan-1")));
    let mut req = sample_request();
    req.allow_text = false;

    run_ask_create(&api, &db_path, daemon_up, &req, None)
        .await
        .unwrap();

    let edits = api.edit_components_calls.borrow();
    let (_, _, components) = &edits[0];
    let buttons = components[0]["components"].as_array().unwrap();
    assert_eq!(buttons.len(), 2, "no trailing text button expected");

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn create_errors_when_daemon_is_not_running() {
    let db_path = unique_db_path("create-daemon-down");
    let api = MockDiscordApi::new();

    let err = run_ask_create(&api, &db_path, || Ok(false), &sample_request(), None)
        .await
        .unwrap_err();

    assert_eq!(err.kind, ErrorKind::Usage);
    assert!(err.message.contains("daemon not running"));
    assert_eq!(api.send_calls.borrow().len(), 0);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn create_marks_message_and_propagates_error_when_components_patch_fails() {
    let db_path = unique_db_path("create-patch-fails");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("557", "chan-1")));
    // Second queued response: the best-effort orphan-marker reply.
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("558", "chan-1")));
    api.edit_components_responses
        .borrow_mut()
        .push_back(Err(AppError::new(ErrorKind::Api, "components rejected")));

    let err = run_ask_create(&api, &db_path, daemon_up, &sample_request(), None)
        .await
        .unwrap_err();

    assert_eq!(err.kind, ErrorKind::Api);
    assert_eq!(err.message, "components rejected");

    // Original send + a best-effort orphan marker reply.
    let sends = api.send_calls.borrow();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[1].reply_to.as_deref(), Some("557"));
    assert!(sends[1].content.contains("질문 등록 실패"));
    assert_eq!([sends[0].is_answer, sends[1].is_answer], [false, true]);

    let store = AskStore::open(&db_path).unwrap();
    assert!(
        store.get_ask("557").unwrap().is_none(),
        "a failed components PATCH must not leave a DB row behind"
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

/// P2-1: a components PATCH that succeeds but a subsequent `insert_ask`
/// failure must leave the message in the same "clearly not answerable" state
/// as the PATCH-failure branch — stripped buttons plus the orphan marker —
/// rather than a silent orphan with live buttons nobody can resolve.
/// `insert_pending_ask` fails here because `AskStore::open`'s
/// `create_dir_all(parent)` cannot create a directory where a plain file of
/// the same name already exists — a black-box way to force the insert step
/// to fail without touching `insert_ask` itself.
#[tokio::test]
async fn create_orphans_message_when_insert_fails_after_components_patch_succeeds() {
    let db_path = unique_db_path("create-insert-fails");
    std::fs::write(db_path.parent().unwrap(), b"not a directory").unwrap();
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("600", "chan-1")));
    api.edit_components_responses.borrow_mut().push_back(Ok(()));
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("601", "chan-1")));

    let err = run_ask_create(&api, &db_path, daemon_up, &sample_request(), None)
        .await
        .unwrap_err();

    assert_eq!(err.kind, ErrorKind::Internal);

    let edits = api.edit_components_calls.borrow();
    assert_eq!(
        edits.len(),
        2,
        "the attach PATCH plus the orphan button-strip PATCH"
    );
    assert_eq!(
        edits[1].2,
        serde_json::json!([]),
        "the second PATCH must strip the buttons"
    );

    let sends = api.send_calls.borrow();
    assert_eq!(sends.len(), 2, "the question send plus the orphan marker");
    assert_eq!(sends[1].reply_to.as_deref(), Some("600"));
    assert!(sends[1].content.contains("질문 등록 실패"));

    std::fs::remove_file(db_path.parent().unwrap()).ok();
}

#[test]
fn create_rejects_option_label_over_80_chars() {
    let mut req = sample_request();
    req.options = vec!["a".repeat(81)];
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_accepts_option_label_at_80_char_limit() {
    let mut req = sample_request();
    req.options = vec!["a".repeat(80)];
    assert!(validate_ask_create(&req).is_ok());
}

#[test]
fn create_rejects_timeout_over_30_days() {
    let mut req = sample_request();
    req.timeout_secs = 30 * 24 * 60 * 60 + 1;
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_accepts_timeout_at_30_day_upper_bound() {
    let mut req = sample_request();
    req.timeout_secs = 30 * 24 * 60 * 60;
    assert!(validate_ask_create(&req).is_ok());
}

#[test]
fn create_rejects_zero_options() {
    let mut req = sample_request();
    req.options = vec![];
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_rejects_more_than_four_options() {
    let mut req = sample_request();
    req.options = vec!["a", "b", "c", "d", "e"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_rejects_blank_option_label() {
    let mut req = sample_request();
    req.options = vec!["yes".to_owned(), "  ".to_owned()];
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_rejects_blank_question() {
    let mut req = sample_request();
    req.question = "   ".to_owned();
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_rejects_zero_timeout() {
    let mut req = sample_request();
    req.timeout_secs = 0;
    let err = validate_ask_create(&req).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
}

#[test]
fn create_accepts_four_options_with_allow_text() {
    // 4 options + the text button = exactly the 5-button action-row ceiling.
    let mut req = sample_request();
    req.options = vec!["a", "b", "c", "d"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    req.allow_text = true;
    assert!(validate_ask_create(&req).is_ok());
}

// --- allowed users + multi-select ---------------------------------------------

fn many_options(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("opt{i}")).collect()
}

#[tokio::test]
async fn create_persists_allowed_users_and_multi_flag() {
    let db_path = unique_db_path("create-scoped");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("600", "chan-1")));
    let mut req = sample_request();
    req.allowed_users = vec!["111".to_owned(), "222".to_owned()];
    req.multi_select = true;

    run_ask_create(&api, &db_path, daemon_up, &req, None)
        .await
        .unwrap();

    let record = AskStore::open(&db_path)
        .unwrap()
        .get_ask("600")
        .unwrap()
        .unwrap();
    assert_eq!(
        record.allowed_users,
        vec!["111".to_owned(), "222".to_owned()]
    );
    assert!(record.multi_select);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn create_multi_select_sends_select_menu_with_text_button_row() {
    let db_path = unique_db_path("create-multi");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("601", "chan-1")));
    let mut req = sample_request();
    req.multi_select = true;
    req.allow_text = true;

    run_ask_create(&api, &db_path, daemon_up, &req, None)
        .await
        .unwrap();

    let edits = api.edit_components_calls.borrow();
    assert_eq!(
        edits[0].2,
        serde_json::json!([
            {
                "type": 1,
                "components": [{
                    "type": 3,
                    "custom_id": "ask:601:sel",
                    "options": [
                        { "label": "yes", "value": "0" },
                        { "label": "no", "value": "1" },
                    ],
                    "min_values": 1,
                    "max_values": 2,
                }]
            },
            {
                "type": 1,
                "components": [
                    { "type": 2, "style": 2, "label": "✏️ 직접 입력", "custom_id": "ask:601:text" }
                ]
            }
        ])
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[test]
fn multi_select_accepts_up_to_25_options_and_rejects_26() {
    let mut req = sample_request();
    req.multi_select = true;
    req.options = many_options(25);
    assert!(validate_ask_create(&req).is_ok());
    req.options = many_options(26);
    assert_eq!(
        validate_ask_create(&req).unwrap_err().kind,
        ErrorKind::Usage
    );
}

#[test]
fn single_select_still_caps_at_four_options() {
    let mut req = sample_request();
    req.options = many_options(5);
    assert_eq!(
        validate_ask_create(&req).unwrap_err().kind,
        ErrorKind::Usage
    );
}

#[test]
fn multi_select_label_cap_is_100_chars() {
    let mut req = sample_request();
    req.multi_select = true;
    req.options = vec!["x".repeat(100)];
    assert!(validate_ask_create(&req).is_ok());
    req.options = vec!["x".repeat(101)];
    assert_eq!(
        validate_ask_create(&req).unwrap_err().kind,
        ErrorKind::Usage
    );
}

#[test]
fn allowed_user_must_be_numeric_id() {
    let mut req = sample_request();
    req.allowed_users = vec!["123".to_owned()];
    assert!(validate_ask_create(&req).is_ok());
    for bad in ["", "abc", "12 3", "<@123>"] {
        req.allowed_users = vec![bad.to_owned()];
        assert_eq!(
            validate_ask_create(&req).unwrap_err().kind,
            ErrorKind::Usage
        );
    }
}

#[tokio::test]
async fn rejected_multi_select_request_sends_nothing() {
    let db_path = unique_db_path("create-multi-too-many");
    let api = MockDiscordApi::new();
    let mut req = sample_request();
    req.multi_select = true;
    req.options = many_options(26);

    let err = run_ask_create(&api, &db_path, daemon_up, &req, None)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);
    assert_eq!(api.send_calls.borrow().len(), 0);
}

#[tokio::test]
async fn multi_choice_answer_surfaces_as_array_in_result_and_wait() {
    let db_path = unique_db_path("multi-result");
    let store = AskStore::open(&db_path).unwrap();
    let mut ask = sample_ask("ask-m", "2999-01-01T00:00:00Z");
    ask.multi_select = true;
    store.insert_ask(ask).unwrap();
    store
        .try_answer(
            "ask-m",
            "multi_choice",
            r#"["yes","no"]"#,
            "u1",
            "2024-01-01T00:00:10Z",
        )
        .unwrap();
    drop(store);

    let expected = AskResultData::Answered {
        ask_id: "ask-m".into(),
        kind: "multi_choice".into(),
        value: serde_json::json!(["yes", "no"]),
        answered_by: "u1".into(),
        answered_at: "2024-01-01T00:00:10Z".into(),
    };
    assert_eq!(
        run_ask_result(&db_path, "ask-m").unwrap(),
        Payload::AskResult(expected.clone())
    );
    let sleeper = FakeSleeper::new();
    match run_ask_wait(&db_path, &sleeper, "ask-m", 10, 1)
        .await
        .unwrap()
    {
        Payload::AskWait(d) => {
            assert!(!d.timed_out);
            assert_eq!(d.result, expected);
        }
        other => panic!("expected AskWait, got {other:?}"),
    }

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

// --- ask result ----------------------------------------------------------

#[test]
fn result_reports_pending() {
    let db_path = unique_db_path("result-pending");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-1", "2999-01-01T00:00:00Z"))
        .unwrap();

    let payload = run_ask_result(&db_path, "ask-1").unwrap();
    assert_eq!(
        payload,
        Payload::AskResult(AskResultData::Pending {
            ask_id: "ask-1".into()
        })
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[test]
fn result_reports_answered_with_all_fields() {
    let db_path = unique_db_path("result-answered");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-2", "2999-01-01T00:00:00Z"))
        .unwrap();
    store
        .try_answer("ask-2", "choice", "yes", "u1", "2024-01-01T00:00:10Z")
        .unwrap();

    let payload = run_ask_result(&db_path, "ask-2").unwrap();
    assert_eq!(
        payload,
        Payload::AskResult(AskResultData::Answered {
            ask_id: "ask-2".into(),
            kind: "choice".into(),
            value: "yes".into(),
            answered_by: "u1".into(),
            answered_at: "2024-01-01T00:00:10Z".into(),
        })
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[test]
fn result_reports_timed_out() {
    let db_path = unique_db_path("result-timed-out");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-3", "2000-01-01T00:00:00Z"))
        .unwrap();
    assert!(store.try_timeout("ask-3").unwrap());

    let payload = run_ask_result(&db_path, "ask-3").unwrap();
    assert_eq!(
        payload,
        Payload::AskResult(AskResultData::TimedOut {
            ask_id: "ask-3".into()
        })
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[test]
fn result_errors_for_unknown_ask_id() {
    let db_path = unique_db_path("result-missing");
    AskStore::open(&db_path).unwrap(); // create the db file, no rows

    let err = run_ask_result(&db_path, "does-not-exist").unwrap_err();
    assert_eq!(err.kind, ErrorKind::Usage);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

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

// --- ask wait --------------------------------------------------------------

#[tokio::test]
async fn wait_returns_immediately_when_already_answered() {
    let db_path = unique_db_path("wait-already-answered");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-4", "2999-01-01T00:00:00Z"))
        .unwrap();
    store
        .try_answer("ask-4", "text", "sure", "u2", "2024-01-01T00:00:10Z")
        .unwrap();
    let sleeper = FakeSleeper::new();

    let payload = run_ask_wait(&db_path, &sleeper, "ask-4", 30, 5)
        .await
        .unwrap();

    match payload {
        Payload::AskWait(d) => {
            assert!(!d.timed_out);
            assert_eq!(
                d.result,
                AskResultData::Answered {
                    ask_id: "ask-4".into(),
                    kind: "text".into(),
                    value: "sure".into(),
                    answered_by: "u2".into(),
                    answered_at: "2024-01-01T00:00:10Z".into(),
                }
            );
        }
        other => panic!("expected AskWait, got {other:?}"),
    }
    assert_eq!(sleeper.calls.borrow().len(), 0);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

/// A [`Sleeper`] that answers the ask as a side effect of its first sleep —
/// stands in for "someone clicked a button during this poll interval"
/// without depending on real wall-clock timing.
struct AnswerDuringFirstSleep<'a> {
    db_path: &'a Path,
    ask_id: &'a str,
}

impl Sleeper for AnswerDuringFirstSleep<'_> {
    async fn sleep(&self, _dur: Duration) {
        let store = AskStore::open(self.db_path).unwrap();
        store
            .try_answer(self.ask_id, "choice", "yes", "u1", "2024-01-01T00:00:10Z")
            .unwrap();
    }
}

#[tokio::test]
async fn wait_polls_and_returns_as_soon_as_answered() {
    let db_path = unique_db_path("wait-polls-until-answered");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-5", "2999-01-01T00:00:00Z"))
        .unwrap();
    let sleeper = AnswerDuringFirstSleep {
        db_path: &db_path,
        ask_id: "ask-5",
    };

    // timeout 15 / interval 5 -> 3 polls budgeted; the ask is answered during
    // the sleep after poll 1, so poll 2 must see it and return without a
    // third poll or second sleep.
    let payload = run_ask_wait(&db_path, &sleeper, "ask-5", 15, 5)
        .await
        .unwrap();

    match payload {
        Payload::AskWait(d) => {
            assert!(!d.timed_out);
            assert!(matches!(d.result, AskResultData::Answered { .. }));
        }
        other => panic!("expected AskWait, got {other:?}"),
    }

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn wait_exhausts_poll_budget_and_reports_poll_timed_out() {
    let db_path = unique_db_path("wait-poll-timeout");
    let store = AskStore::open(&db_path).unwrap();
    // Deadline far in the future: the ask itself must not expire during this
    // test, isolating the poll-budget-exhaustion path.
    store
        .insert_ask(sample_ask("ask-6", "2999-01-01T00:00:00Z"))
        .unwrap();
    let sleeper = FakeSleeper::new();

    let payload = run_ask_wait(&db_path, &sleeper, "ask-6", 15, 5)
        .await
        .unwrap();

    match payload {
        Payload::AskWait(d) => {
            assert!(d.timed_out, "poll budget exhaustion must set timed_out");
            assert_eq!(
                d.result,
                AskResultData::Pending {
                    ask_id: "ask-6".into()
                }
            );
        }
        other => panic!("expected AskWait, got {other:?}"),
    }
    // ceil(15/5) = 3 polls, 2 sleeps between them.
    assert_eq!(sleeper.calls.borrow().len(), 2);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn wait_falls_back_to_local_try_timeout_when_ask_deadline_already_passed() {
    let db_path = unique_db_path("wait-expiry-fallback");
    let store = AskStore::open(&db_path).unwrap();
    // Deadline already in the past — simulates a daemon that is down/slow to
    // run its own expiry sweep.
    store
        .insert_ask(sample_ask("ask-7", "2000-01-01T00:00:00Z"))
        .unwrap();
    let sleeper = FakeSleeper::new();

    let payload = run_ask_wait(&db_path, &sleeper, "ask-7", 15, 5)
        .await
        .unwrap();

    match payload {
        Payload::AskWait(d) => {
            // Resolved via the ask's own overdue deadline, not the poll budget.
            assert!(!d.timed_out);
            assert_eq!(
                d.result,
                AskResultData::TimedOut {
                    ask_id: "ask-7".into()
                }
            );
        }
        other => panic!("expected AskWait, got {other:?}"),
    }
    assert_eq!(
        sleeper.calls.borrow().len(),
        0,
        "expiry fallback must resolve on the first poll"
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn wait_rejects_interval_zero() {
    let db_path = unique_db_path("wait-interval-zero");
    let sleeper = FakeSleeper::new();

    let err = run_ask_wait(&db_path, &sleeper, "ask-8", 30, 0)
        .await
        .unwrap_err();

    assert_eq!(err.kind, ErrorKind::Usage);
}

/// P3: `--timeout 0` is deliberately *not* rejected — pinning the same
/// convention `discord wait` already established (`commands/wait.rs`
/// rejects `interval == 0` but not `timeout == 0`, via
/// `max_polls = timeout.div_ceil(interval).max(1)`): a zero poll budget
/// still runs exactly one immediate poll rather than erroring. `ask wait`
/// mirrors that same expression, so this locks in the existing behavior
/// rather than introducing a new rejection that would diverge from it.
#[tokio::test]
async fn wait_with_zero_timeout_polls_once_immediately_without_sleeping() {
    let db_path = unique_db_path("wait-zero-timeout");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-9", "2999-01-01T00:00:00Z"))
        .unwrap();
    let sleeper = FakeSleeper::new();

    let payload = run_ask_wait(&db_path, &sleeper, "ask-9", 0, 5)
        .await
        .unwrap();

    match payload {
        Payload::AskWait(d) => {
            assert!(
                d.timed_out,
                "a zero poll budget must report poll_timed_out after the single poll"
            );
            assert_eq!(
                d.result,
                AskResultData::Pending {
                    ask_id: "ask-9".into()
                }
            );
        }
        other => panic!("expected AskWait, got {other:?}"),
    }
    assert_eq!(
        sleeper.calls.borrow().len(),
        0,
        "a single immediate poll needs no sleep"
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

/// P3: `--interval` exceeding `--timeout` still runs exactly one poll
/// (`ceil(timeout / interval) == 1`) rather than erroring or looping —
/// pinning the existing arithmetic's behavior at this edge.
#[tokio::test]
async fn wait_with_interval_greater_than_timeout_still_polls_exactly_once() {
    let db_path = unique_db_path("wait-interval-gt-timeout");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("ask-10", "2999-01-01T00:00:00Z"))
        .unwrap();
    let sleeper = FakeSleeper::new();

    let payload = run_ask_wait(&db_path, &sleeper, "ask-10", 10, 100)
        .await
        .unwrap();

    match payload {
        Payload::AskWait(d) => {
            assert!(d.timed_out);
            assert_eq!(
                d.result,
                AskResultData::Pending {
                    ask_id: "ask-10".into()
                }
            );
        }
        other => panic!("expected AskWait, got {other:?}"),
    }
    assert_eq!(
        sleeper.calls.borrow().len(),
        0,
        "a single poll needs no sleep regardless of the interval value"
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn wait_errors_for_unknown_ask_id() {
    let db_path = unique_db_path("wait-missing");
    AskStore::open(&db_path).unwrap();
    let sleeper = FakeSleeper::new();

    let err = run_ask_wait(&db_path, &sleeper, "does-not-exist", 10, 5)
        .await
        .unwrap_err();

    assert_eq!(err.kind, ErrorKind::Usage);

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

// --- CLI <-> daemon contract round trip -------------------------------------
//
// Every test above (and every test in `daemon::interactions::tests`) exercises
// one side of the HITL contract against a fixture it wrote itself: `ask
// create`'s tests assert the `custom_id`/DB shape it produces, the daemon's
// tests hand-build an INTERACTION_CREATE payload with a matching id. Neither
// catches the two sides drifting apart from each other. These tests run both
// real functions back to back against the same on-disk store, so the
// `custom_id` the daemon parses is the exact one `ask create` emitted.

#[tokio::test]
async fn create_to_choice_click_to_result_round_trips_through_the_real_contract() {
    let db_path = unique_db_path("e2e-choice");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("900", "chan-1")));

    let create_payload = run_ask_create(&api, &db_path, daemon_up, &sample_request(), None)
        .await
        .unwrap();
    let ask_id = match create_payload {
        Payload::AskCreate(d) => d.ask_id,
        other => panic!("expected AskCreate, got {other:?}"),
    };

    // Pulled from the actual PATCH `ask create` sent — not a hand-rolled
    // fixture string — so a drift in the custom_id convention on either side
    // fails this test instead of silently passing.
    let custom_id = {
        let edits = api.edit_components_calls.borrow();
        edits[0].2[0]["components"][1]["custom_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(custom_id, format!("ask:{ask_id}:opt:1"));

    let click_payload = serde_json::json!({
        "id": "int1",
        "token": "tok1",
        "type": 3,
        "data": { "custom_id": custom_id, "component_type": 2 },
        "member": { "user": { "id": "clicker-1" } }
    });
    let store = AskStore::open(&db_path).unwrap();
    crate::daemon::handle_interaction(&api, &store, &click_payload, "2024-01-01T00:00:05Z")
        .await
        .unwrap();
    drop(store);

    let result = run_ask_result(&db_path, &ask_id).unwrap();
    assert_eq!(
        result,
        Payload::AskResult(AskResultData::Answered {
            ask_id: ask_id.clone(),
            kind: "choice".into(),
            value: "no".into(),
            answered_by: "clicker-1".into(),
            answered_at: "2024-01-01T00:00:05Z".into(),
        })
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn create_to_modal_submit_to_result_round_trips_through_the_real_contract() {
    let db_path = unique_db_path("e2e-text");
    let api = MockDiscordApi::new();
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("901", "chan-1")));

    let create_payload = run_ask_create(&api, &db_path, daemon_up, &sample_request(), None)
        .await
        .unwrap();
    let ask_id = match create_payload {
        Payload::AskCreate(d) => d.ask_id,
        other => panic!("expected AskCreate, got {other:?}"),
    };

    let modal_submit_payload = serde_json::json!({
        "id": "int2",
        "token": "tok2",
        "type": 5,
        "data": {
            "custom_id": format!("ask:{ask_id}:text"),
            "components": [{
                "type": 18,
                "component": { "type": 4, "custom_id": "answer", "value": "ship it" }
            }]
        },
        "member": { "user": { "id": "clicker-2" } }
    });
    let store = AskStore::open(&db_path).unwrap();
    crate::daemon::handle_interaction(&api, &store, &modal_submit_payload, "2024-01-01T00:00:05Z")
        .await
        .unwrap();
    drop(store);

    let result = run_ask_result(&db_path, &ask_id).unwrap();
    assert_eq!(
        result,
        Payload::AskResult(AskResultData::Answered {
            ask_id: ask_id.clone(),
            kind: "text".into(),
            value: "ship it".into(),
            answered_by: "clicker-2".into(),
            answered_at: "2024-01-01T00:00:05Z".into(),
        })
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

// --- wait's local expiry fallback vs. the daemon's periodic sweep -----------

/// Real 2-connection race between `ask wait`'s local `try_timeout` fallback
/// (spec §4 step 5's "daemon down/slow" escape hatch) and the daemon's own
/// periodic `expire_and_disable` sweep, both acting on the same overdue ask
/// from independent connections/threads (mirrors
/// `common::store::tests::two_connections_racing_click_and_expire_exactly_one_wins`,
/// but for the two paths that both resolve to the *same* terminal status).
/// Unlike a click-vs-expire race there is no "wrong winner" to assert against
/// — both write `timed_out` — so the invariant under test is that the ask
/// converges to `timed_out` and `ask wait` reports it consistently however the
/// two interleave, with neither side erroring on the other's write.
#[tokio::test]
async fn wait_local_expiry_and_daemon_sweep_race_without_diverging() {
    let db_path = unique_db_path("wait-vs-daemon-expire-race");
    let setup = AskStore::open(&db_path).unwrap();
    setup
        .insert_ask(sample_ask("race-ask", "2024-01-01T00:00:00Z")) // already overdue
        .unwrap();
    drop(setup);

    let wait_db_path = db_path.clone();
    let wait_handle = std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            run_ask_wait(&wait_db_path, &FakeSleeper::new(), "race-ask", 5, 5).await
        })
    });

    let expire_db_path = db_path.clone();
    let expire_handle = std::thread::spawn(move || {
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let store = AskStore::open(&expire_db_path).unwrap();
            let api = MockDiscordApi::new();
            let mut retry_queue = crate::daemon::ExpireRetryQueue::new();
            crate::daemon::expire_and_disable(
                &api,
                &store,
                "2024-01-01T00:00:10Z",
                &mut retry_queue,
            )
            .await
        })
    });

    let wait_result = wait_handle.join().unwrap().unwrap();
    expire_handle.join().unwrap().unwrap();

    match wait_result {
        Payload::AskWait(d) => {
            assert!(
                !d.timed_out,
                "resolved via the ask's own overdue deadline, not the poll budget"
            );
            assert_eq!(
                d.result,
                AskResultData::TimedOut {
                    ask_id: "race-ask".into()
                }
            );
        }
        other => panic!("expected AskWait, got {other:?}"),
    }

    let verify = AskStore::open(&db_path).unwrap();
    assert_eq!(
        verify.get_ask("race-ask").unwrap().unwrap().status,
        AskStatus::TimedOut
    );

    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

// --- ask create --orca-chat ----------------------------------------------

/// Creates ask 700 in `channel` for chat-a.
async fn create_for_chat(
    api: &MockDiscordApi,
    db_path: &Path,
    channel: &str,
) -> Result<Payload, AppError> {
    let link = ReplyLink::prepare(db_path, "chat-a", Some(0), &listening_config(), daemon_up)?;
    let mut req = sample_request();
    req.channel_id = channel.to_owned();
    api.channel_responses
        .borrow_mut()
        .push_back(Ok(ChannelInfo {
            id: channel.to_owned(),
            kind: 0,
            parent_id: None,
        }));
    api.send_responses
        .borrow_mut()
        .push_back(Ok(sent_message("700", channel)));
    run_ask_create(api, db_path, daemon_up, &req, Some(link)).await
}

async fn press(api: &MockDiscordApi, store: &AskStore) {
    let click = serde_json::json!({
        "id": "701", "token": "t", "type": 3,
        "data": {"custom_id": "ask:700:opt:0"}, "member": {"user": {"id": "11"}},
    });
    handle_interaction(api, store, &click, &now_rfc3339())
        .await
        .unwrap();
}

#[tokio::test]
async fn answer_of_an_ask_for_a_chat_is_owed_to_it_and_still_in_the_result() {
    let db_path = unique_db_path("chat-owed");
    let api = MockDiscordApi::new();
    create_for_chat(&api, &db_path, "chan1").await.unwrap();
    let store = AskStore::open(&db_path).unwrap();
    assert_eq!(store.thread_chat("700").unwrap().as_deref(), Some("chat-a"));
    assert_eq!(
        store
            .listened_question("chan1", &now_rfc3339(), "999")
            .unwrap(),
        None,
        "plain messages are not taken"
    );

    press(&api, &store).await;

    assert_eq!(store.count_undelivered().unwrap(), 1);
    assert!(matches!(
        run_ask_result(&db_path, "700").unwrap(),
        Payload::AskResult(AskResultData::Answered { value, .. }) if value == "yes"
    ));
    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn ask_for_a_chat_is_refused_where_the_daemon_hears_nothing() {
    let db_path = unique_db_path("chat-deaf");
    let api = MockDiscordApi::new();
    let err = create_for_chat(&api, &db_path, "elsewhere")
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Config);
    assert!(api.send_calls.borrow().is_empty());
    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}

#[tokio::test]
async fn ask_that_could_not_be_recorded_leaves_no_link() {
    let db_path = unique_db_path("chat-orphan");
    let store = AskStore::open(&db_path).unwrap();
    store
        .insert_ask(sample_ask("700", "2024-01-01T01:00:00Z"))
        .unwrap();
    let api = MockDiscordApi::new();
    let marker = sent_message("700", "chan1");
    api.send_responses.borrow_mut().push_back(Ok(marker));
    create_for_chat(&api, &db_path, "chan1").await.unwrap_err();

    assert!(api.send_calls.borrow().iter().all(|sent| sent.is_answer));
    assert_eq!(
        api.edit_components_calls.borrow()[1].2,
        serde_json::json!([])
    );
    assert_eq!(store.thread_chat("700").unwrap(), None);
    press(&api, &store).await;
    assert_eq!(store.count_undelivered().unwrap(), 0);
    std::fs::remove_dir_all(db_path.parent().unwrap()).ok();
}
