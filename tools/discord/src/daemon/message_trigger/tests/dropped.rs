//! What the daemon's log says about the messages it does not pass on.

use super::*;
use crate::common::stderr::take_printed;
use crate::daemon::testutil::refused_with;

/// The log lines printed since the last call, without their time.
fn logged() -> Vec<String> {
    let lines = take_printed().into_iter();
    lines
        .map(|line| line.split_once(" daemon: ").unwrap().1.to_owned())
        .collect()
}

/// Those that name a message.
fn logged_messages() -> Vec<String> {
    let mut lines = logged();
    lines.retain(|line| line.contains("message "));
    lines.retain(|line| !line.starts_with("ignoring messages for the bot in "));
    lines
}

const OTHER_BOT: &str = "888";

/// `trigger_bots` lists `bots`.
fn settings_with_bots(bots: &[&str]) -> MessageTriggerSettings {
    settings_from(&format!(
        r#","default_workdir":{},"trigger_bots":{}{}"#,
        serde_json::to_string(default_dir().to_str().unwrap()).unwrap(),
        serde_json::to_string(bots).unwrap(),
        orca_extra()
    ))
}

fn of_kind(mut payload: serde_json::Value, kind: u8) -> serde_json::Value {
    payload["type"] = kind.into();
    payload
}

fn by_other_bot(payload: serde_json::Value) -> serde_json::Value {
    authored_by_bot(payload, OTHER_BOT)
}

struct Dropped {
    trigger_bots: &'static [&'static str],
    payload: serde_json::Value,
    place: Option<ChannelInfo>,
    reason: &'static str,
}

/// One for every way a bot's message ends without being accepted.
fn dropped_messages() -> Vec<Dropped> {
    let both: &[&str] = &[BOT, OTHER_BOT];
    let not_addressed = "no mention of the bot and no conversation";
    let not_listed = "post of a bot that is not in trigger_bots";
    [
        (
            &[][..],
            own(plain("c1", "101")),
            None,
            "own post, not in trigger_bots",
        ),
        (
            both,
            own(reply(ISSUE, "102", "9")),
            None,
            "own answer in an issue channel",
        ),
        (both, own(plain("c1", "103")), None, not_addressed),
        (both, own(plain("t1", "104")), None, not_addressed),
        (
            both,
            own(of_kind(plain("c1", "105"), 18)),
            None,
            "system message",
        ),
        (&[], by_other_bot(mention("c1", "106")), None, not_listed),
        (&[], by_other_bot(plain(ISSUE, "107")), None, not_listed),
        (both, by_other_bot(plain("c1", "108")), None, not_addressed),
        (
            both,
            by_other_bot(of_kind(plain("c1", "109"), 6)),
            None,
            "system message",
        ),
        (
            both,
            by_other_bot(mention("c9", "110")),
            Some(text_channel("c9")),
            "its channel is not in config",
        ),
        (
            both,
            by_other_bot(plain("t8", "111")),
            Some(thread("t8", "c2")),
            not_addressed,
        ),
    ]
    .map(|(trigger_bots, payload, place, reason)| Dropped {
        trigger_bots,
        payload,
        place: place.map(Result::unwrap),
        reason,
    })
    .into()
}

/// A thread is looked up only while a question is open in some channel.
fn store_for(dropped: &Dropped) -> AskStore {
    let store = AskStore::open_in_memory().unwrap();
    if dropped.payload["channel_id"] == "t8" {
        store.set_thread_chat("9", "chat-a", NOW).unwrap();
        store.listen_in_channel("c1", "9", LATER).unwrap();
    }
    store
}

fn line_for(payload: &serde_json::Value, reason: &str) -> String {
    let field = |name: &str| payload[name].as_str().unwrap().to_owned();
    let (id, channel_id) = (field("id"), field("channel_id"));
    format!("message {id} in {channel_id} -> dropped ({reason})")
}

#[tokio::test]
async fn dropped_message_of_a_bot_is_logged_once_however_often_it_comes() {
    for dropped in dropped_messages() {
        let store = store_for(&dropped);
        let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
        logged();
        for _restart in 0..2 {
            let settings = settings_with_bots(dropped.trigger_bots);
            let mut trigger = trigger_full(settings, &runner, &orca, &store);
            let api = api_with_channels(dropped.place.iter().cloned().map(Ok).collect());
            for _repeated_event in 0..2 {
                let outcome = trigger.handle(&api, &dropped.payload).await.unwrap();
                assert_eq!(outcome, None);
            }
        }

        assert_eq!(
            logged_messages(),
            [line_for(&dropped.payload, dropped.reason)]
        );
        assert!(orca.calls.borrow().is_empty());
    }
}

#[tokio::test]
async fn dropped_message_of_a_person_is_not_logged() {
    let store = AskStore::open_in_memory().unwrap();
    let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
    let mut trigger = trigger_full(settings_with_bots(&[]), &runner, &orca, &store);
    let api = api_with_channels(vec![text_channel("c9")]);
    logged();
    for payload in [plain("c1", "101"), mention("c9", "102")] {
        assert_eq!(trigger.handle(&api, &payload).await.unwrap(), None);
    }
    assert!(logged_messages().is_empty());
}

/// The bot's own issue has a chat once it arrived, which makes it look like an
/// answer.
#[tokio::test]
async fn accepted_message_that_comes_again_is_not_logged_as_dropped() {
    let store = AskStore::open_in_memory().unwrap();
    let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
    let api = api_with_channels(vec![text_channel(ISSUE)]);
    let mut trigger = trigger_full(settings_with_bots(&[BOT]), &runner, &orca, &store);
    let issue = own(plain(ISSUE, "101"));
    logged();
    let first = trigger.handle(&api, &issue).await.unwrap();
    let again = trigger.handle(&api, &issue).await.unwrap();

    assert_eq!((first, again), (Some(Trigger::IssueChannel), None));
    assert!(logged_messages().is_empty());
}

/// A page is read again until every message in it was handled.
#[tokio::test(start_paused = true)]
async fn missed_page_read_again_logs_a_dropped_message_once() {
    let store = AskStore::open_in_memory().unwrap();
    store.set_newest_seen(&id_from(2 * HOUR)).unwrap();
    let mut messages = vec![
        own(written(plain("c1", ""), HOUR + 2)),
        by_other_bot(written(mention("c1", ""), HOUR + 1)),
    ];
    let dropped: Vec<_> = messages
        .iter()
        .zip([
            "own post, not in trigger_bots",
            "post of a bot that is not in trigger_bots",
        ])
        .map(|(payload, reason)| line_for(payload, reason))
        .collect();
    messages.extend((0..12).map(|n| written(mention("c1", ""), HOUR - n)));
    let api = missed(messages);
    let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
    logged();
    for _restart in 0..2 {
        *api.channel_responses.borrow_mut() = [text_channel("c1")].into();
        let settings = settings_with_bots(&[]);
        let mut trigger = trigger_full(settings, &runner, &orca, &store);
        passes(&mut trigger, &api, 3).await;
    }

    assert_eq!(orca.calls.borrow().len(), 12);
    assert!(api.after_calls.borrow().len() > 3, "the page is read again");
    let mut lines = logged_messages();
    lines.retain(|line| line.contains("dropped"));
    assert_eq!(lines, dropped);
}

#[tokio::test(start_paused = true)]
async fn missed_message_that_cannot_be_read_is_logged_without_its_text() {
    let store = AskStore::open_in_memory().unwrap();
    store.set_newest_seen(&id_from(2 * HOUR)).unwrap();
    let mut broken = written(plain("c1", ""), HOUR);
    broken["type"] = "private words".into();
    let line = line_for(&broken, "could not be read");
    let api = missed(vec![broken]);
    let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
    logged();
    for _restart in 0..2 {
        let settings = settings_with_bots(&[]);
        passes(&mut trigger_full(settings, &runner, &orca, &store), &api, 1).await;
    }
    assert_eq!(logged_messages(), [line]);
}

#[tokio::test]
async fn event_that_is_no_readable_message_is_logged_without_its_text() {
    let store = AskStore::open_in_memory().unwrap();
    let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
    let mut trigger = trigger_full(settings_with_bots(&[]), &runner, &orca, &store);
    let mut broken = mention("77", "101");
    broken["type"] = "private words".into();
    logged();
    let outcome = trigger.handle(&MockDiscordApi::new(), &broken).await;
    assert_eq!(outcome.unwrap(), None);
    assert_eq!(logged_messages(), [line_for(&broken, "could not be read")]);
}

#[tokio::test]
async fn message_that_can_never_be_judged_is_logged_once_with_its_channel() {
    let store = AskStore::open_in_memory().unwrap();
    let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
    let mut trigger = trigger_full(settings_with_bots(&[]), &runner, &orca, &store);
    let api = missed(vec![]);
    let now = now_rfc3339();
    logged();
    for _repeated in 0..2 {
        store.keep_unjudged("101", "t8", GUILD, PAST).unwrap();
        store.keep_unjudged("102", "t9", GUILD, &now).unwrap();
        trigger.retry_unjudged(&api, &now).await.unwrap();
    }
    assert_eq!(
        logged_messages(),
        [
            "message 101 in t8 -> dropped (its channel was not found for a day)",
            "message 102 in t9 -> dropped (it or its channel does not exist any more)",
        ]
    );
}

/// The record of what was logged is only there to keep lines from repeating.
#[tokio::test]
async fn record_that_does_not_work_keeps_back_neither_the_line_nor_the_messages() {
    let path = dir("drops-unrecorded").join("discord.db");
    let _ = std::fs::remove_file(&path);
    let raw = |sql: &str| {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(sql).unwrap();
    };
    let not_written = "CREATE TRIGGER full BEFORE INSERT ON logged_drops
         BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END";
    for (id, sql) in [(101, not_written), (201, "DROP TABLE logged_drops")] {
        let store = AskStore::open(&path).unwrap();
        raw(sql);
        let (runner, orca) = (FakeRunner::new(), FakeOrca::new());
        let mut trigger = trigger_full(settings_with_bots(&[]), &runner, &orca, &store);
        let api = api_with_channels(vec![text_channel("c1")]);
        let dropped = own(plain("c1", &id.to_string()));
        logged();
        trigger.handle(&api, &dropped).await.unwrap();
        let asked = mention("c1", &(id + 1).to_string());
        let outcome = trigger.handle(&api, &asked).await.unwrap();

        assert_eq!(outcome, Some(Trigger::Mention));
        assert_eq!(orca.chats(), ["new"]);
        let lines = logged_messages();
        assert_eq!(
            lines[0],
            line_for(&dropped, "own post, not in trigger_bots")
        );
        assert!(lines[1].starts_with(&format!("the drop of message {id} may be logged again: ")));
        assert_eq!(lines.len(), 2, "{lines:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn message_given_up_later_has_no_second_line() {
    let store = AskStore::open_in_memory().unwrap();
    let orca = FakeOrca::new()
        .then(orca_off())
        .then(refused_with("operation_unknown"));
    let runner = FakeRunner::new();
    let payload = written(mention("c1", ""), 0);
    let api = missed(vec![payload.clone()]);
    *api.channel_responses.borrow_mut() = [text_channel("c1")].into();
    let mut trigger = trigger_full(settings_with_bots(&[]), &runner, &orca, &store);
    let mut live = payload.clone();
    live["guild_id"] = GUILD.into();
    trigger.handle(&api, &live).await.unwrap_err();
    logged();
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    trigger
        .retry_undelivered(&api, &now_rfc3339())
        .await
        .unwrap();

    let reason = "given up: orca said operation_unknown";
    assert_eq!(logged_messages(), [line_for(&payload, reason)]);
}
