use std::cell::RefCell;

use super::*;
use crate::commands::testutil::MockDiscordApi;
use crate::common::config::OrcaForwardConfig;
use crate::daemon::incoming_message::Placement;
use crate::daemon::testutil::{FakeOrca, orca_off, refused, refused_with};

const NOW: &str = "2026-11-25T00:00:00Z";
const A_MINUTE_LATER: &str = "2026-11-25T00:01:00Z";
const A_DAY_LATER: &str = "2026-11-26T00:00:00Z";

fn message_json(id: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "channel_id": "c1", "type": 0, "content": format!("text of {id}"),
        "author": {"id": "11", "username": "alice"}, "timestamp": NOW,
    })
}

fn message(id: &str) -> IncomingMessage {
    let mut json = message_json(id);
    json["guild_id"] = "g1".into();
    serde_json::from_value(json).unwrap()
}

fn judged(conversation: Option<Conversation>) -> Judgement {
    Judgement {
        trigger: match conversation {
            Some(_) => Trigger::FollowUp,
            None => Trigger::Mention,
        },
        placement: Placement::TopLevel,
        conversation,
    }
}

fn reply_to(id: &str) -> Judgement {
    judged(Some(Conversation::ReplyTo(id.to_owned())))
}

/// The daemon's settings and what it did, for one test.
struct Bench {
    api: MockDiscordApi,
    orca: FakeOrca,
    store: AskStore,
    forward: OrcaForward,
    deciders: HashSet<String>,
    undelivered: RefCell<Vec<Undelivered>>,
}

impl Bench {
    fn new(orca: FakeOrca) -> Self {
        Self {
            api: MockDiscordApi::new(),
            orca,
            store: AskStore::open_in_memory().unwrap(),
            forward: OrcaForward::from_config(
                &OrcaForwardConfig {
                    cli: "/bin/orca".to_owned(),
                    bot: "b".to_owned(),
                },
                &HashMap::new(),
            )
            .unwrap(),
            deciders: HashSet::new(),
            undelivered: RefCell::new(Vec::new()),
        }
    }

    fn delivery(&self) -> OrcaDelivery<'_, &FakeOrca> {
        OrcaDelivery::new(&self.orca, &self.store)
    }

    async fn pass(&self, delivery: &mut OrcaDelivery<'_, &FakeOrca>, now: &str) {
        let to = Recipient {
            orca: &self.forward,
            decision_user_ids: &self.deciders,
            ack_reaction: Some("👀"),
            bot_user_id: "999",
        };
        let undelivered = delivery.deliver_due(&self.api, &to, now).await.unwrap();
        self.undelivered.borrow_mut().extend(undelivered);
    }

    /// `+👀 m1` for an added reaction, `-` for a removed one.
    fn reactions(&self) -> Vec<String> {
        self.api
            .reaction_calls
            .borrow()
            .iter()
            .map(|call| {
                let sign = if call.remove { '-' } else { '+' };
                format!("{sign}{} {}", call.emoji, call.message_id)
            })
            .collect()
    }

    /// Messages in the order Orca was asked to take them.
    fn tried(&self) -> Vec<String> {
        self.orca
            .calls
            .borrow()
            .iter()
            .map(|(_, body)| {
                let json = body.lines().find(|line| line.starts_with('{')).unwrap();
                let event: serde_json::Value = serde_json::from_str(json).unwrap();
                event["message_id"].as_str().unwrap().to_owned()
            })
            .collect()
    }
}

async fn wait(secs: u64) {
    tokio::time::advance(Duration::from_secs(secs)).await;
}

#[tokio::test(start_paused = true)]
async fn messages_wait_for_orca_to_come_back_and_arrive_in_order() {
    let bench = Bench::new(FakeOrca::new().then(orca_off()).then(orca_off()));
    let mut delivery = bench.delivery();
    delivery.accept(&message("1"), &judged(None), NOW).unwrap();
    bench.pass(&mut delivery, NOW).await;
    delivery.accept(&message("2"), &judged(None), NOW).unwrap();
    bench.pass(&mut delivery, NOW).await;
    assert_eq!(bench.tried(), ["1"], "a paused pass tries nothing");
    assert!(bench.reactions().is_empty());

    wait(5).await;
    bench.pass(&mut delivery, NOW).await;
    wait(15).await;
    bench.pass(&mut delivery, NOW).await;

    assert_eq!(bench.tried(), ["1", "1", "1", "2"]);
    assert_eq!(bench.reactions(), ["+👀 1", "+👀 2"]);
    assert_eq!(bench.store.count_undelivered().unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn orca_is_asked_at_least_every_thirty_seconds_however_long_it_is_off() {
    let bench = Bench::new((0..20).fold(FakeOrca::new(), |orca, _| orca.then(orca_off())));
    let mut delivery = bench.delivery();
    delivery.accept(&message("1"), &judged(None), NOW).unwrap();
    for _ in 0..20 {
        bench.pass(&mut delivery, NOW).await;
        wait(30).await;
    }
    assert_eq!(bench.tried().len(), 20);
}

#[tokio::test(start_paused = true)]
async fn late_message_is_marked_once_and_the_mark_goes_when_it_arrives() {
    let bench = Bench::new(FakeOrca::new().then(orca_off()));
    let mut delivery = bench.delivery();
    delivery.accept(&message("1"), &judged(None), NOW).unwrap();
    bench.pass(&mut delivery, NOW).await;
    assert!(bench.reactions().is_empty());
    bench.pass(&mut delivery, A_MINUTE_LATER).await;
    bench.pass(&mut delivery, A_MINUTE_LATER).await;
    assert_eq!(bench.reactions(), ["+⚠️ 1"]);

    wait(5).await;
    bench.pass(&mut delivery, A_MINUTE_LATER).await;

    assert_eq!(bench.reactions(), ["+⚠️ 1", "+👀 1", "-⚠️ 1"]);
}

#[tokio::test(start_paused = true)]
async fn refused_message_is_given_up_without_holding_up_other_conversations() {
    let bench = Bench::new(FakeOrca::new().then(refused("no")));
    let mut delivery = bench.delivery();
    delivery.accept(&message("1"), &judged(None), NOW).unwrap();
    delivery.accept(&message("2"), &judged(None), NOW).unwrap();
    bench.pass(&mut delivery, NOW).await;
    assert_eq!(bench.tried(), ["1", "2"]);
    assert_eq!(bench.reactions(), ["+👀 2"]);

    for wait_secs in [5, 15, 30, 30] {
        bench.orca.script(refused("no"));
        wait(wait_secs).await;
        bench.pass(&mut delivery, NOW).await;
    }

    assert_eq!(bench.tried(), ["1", "2", "1", "1", "1"]);
    assert_eq!(bench.reactions(), ["+👀 2", "+⚠️ 1"]);
    let last = bench.undelivered.borrow().last().unwrap().reason.clone();
    assert!(last.contains("given up"), "{last}");
}

#[tokio::test(start_paused = true)]
async fn follow_up_waits_for_the_message_that_opens_its_conversation() {
    let bench = Bench::new(FakeOrca::new().then(refused("busy")));
    let mut delivery = bench.delivery();
    delivery.accept(&message("1"), &judged(None), NOW).unwrap();
    delivery.accept(&message("2"), &reply_to("1"), NOW).unwrap();
    delivery.accept(&message("3"), &reply_to("2"), NOW).unwrap();
    bench.pass(&mut delivery, NOW).await;
    assert_eq!(bench.tried(), ["1"]);

    wait(5).await;
    bench.pass(&mut delivery, NOW).await;

    assert_eq!(bench.tried(), ["1", "1", "2", "3"]);
    assert_eq!(bench.orca.chats(), ["new", "new", "chat-new", "chat-new"]);
}

#[tokio::test(start_paused = true)]
async fn chat_that_keeps_refusing_loses_the_message_but_not_its_conversations() {
    let orca = (0..4).fold(FakeOrca::new(), |orca, _| orca.then(refused("closed")));
    let bench = Bench::new(orca);
    bench.store.set_thread_chat("q1", "chat-a", NOW).unwrap();
    let mut delivery = bench.delivery();
    delivery
        .accept(&message("1"), &reply_to("q1"), NOW)
        .unwrap();
    for _ in 0..4 {
        bench.pass(&mut delivery, NOW).await;
        wait(30).await;
    }

    assert_eq!(
        bench.orca.chats(),
        ["chat-a", "chat-a", "chat-a", "chat-a", "new"]
    );
    let chat_of = |id| bench.store.thread_chat(id).unwrap();
    assert_eq!(chat_of("q1").as_deref(), Some("chat-a"));
    assert_eq!(chat_of("1").as_deref(), Some("chat-new"));
    assert_eq!(bench.reactions(), ["+👀 1"]);
}

#[tokio::test]
async fn restart_reads_the_message_again_and_repeats_the_same_request() {
    let bench = Bench::new(FakeOrca::new().then(orca_off()));
    bench.store.set_thread_chat("q1", "chat-a", NOW).unwrap();
    let judgement = judged(Some(Conversation::OpenChannel {
        channel_id: "c1".to_owned(),
        question_id: "q1".to_owned(),
    }));
    {
        let mut before = bench.delivery();
        before.accept(&message("1"), &judgement, NOW).unwrap();
        bench.pass(&mut before, NOW).await;
    }
    bench.api.messages.borrow_mut().push(message_json("1"));

    bench.pass(&mut bench.delivery(), NOW).await;

    assert_eq!(*bench.api.message_calls.borrow(), ["1"]);
    let requests = bench.orca.values_of("--retry-request");
    assert_eq!(requests[0], requests[1]);
    let calls = bench.orca.calls.borrow();
    assert_eq!(calls[0], calls[1]);
    assert!(calls[1].1.contains("text of 1"), "{}", calls[1].1);
}

#[tokio::test]
async fn message_deleted_meanwhile_is_given_up() {
    let bench = Bench::new(FakeOrca::new());
    bench
        .delivery()
        .accept(&message("1"), &judged(None), NOW)
        .unwrap();

    bench.pass(&mut bench.delivery(), NOW).await;

    assert!(bench.tried().is_empty());
    assert_eq!(bench.store.count_undelivered().unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn message_is_given_up_after_a_day_even_while_orca_is_off() {
    let bench = Bench::new(FakeOrca::new().then(orca_off()));
    let mut delivery = bench.delivery();
    delivery.accept(&message("1"), &judged(None), NOW).unwrap();
    bench.pass(&mut delivery, NOW).await;
    bench.pass(&mut delivery, A_DAY_LATER).await;

    assert_eq!(bench.store.count_undelivered().unwrap(), 0);
    assert_eq!(bench.reactions(), ["+⚠️ 1"]);
}

#[tokio::test]
async fn request_orca_already_has_with_another_text_did_arrive() {
    let bench = Bench::new(FakeOrca::new().then(refused_with("request_mismatch")));
    bench.store.set_thread_chat("q1", "chat-a", NOW).unwrap();
    let mut delivery = bench.delivery();
    delivery
        .accept(&message("1"), &reply_to("q1"), NOW)
        .unwrap();
    bench.pass(&mut delivery, NOW).await;

    assert_eq!(bench.reactions(), ["+👀 1"]);
    assert_eq!(
        bench.store.thread_chat("1").unwrap().as_deref(),
        Some("chat-a")
    );
}

#[tokio::test]
async fn request_with_an_unknown_result_is_not_sent_again() {
    for code in ["operation_unknown", "retry_not_replayable"] {
        let bench = Bench::new(FakeOrca::new().then(refused_with(code)));
        let mut delivery = bench.delivery();
        delivery.accept(&message("1"), &judged(None), NOW).unwrap();
        bench.pass(&mut delivery, NOW).await;
        bench.pass(&mut delivery, NOW).await;

        assert_eq!(bench.tried(), ["1"], "{code}");
        assert_eq!(bench.reactions(), ["+⚠️ 1"], "{code}");
    }
}
