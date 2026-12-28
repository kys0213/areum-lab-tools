//! Gets every accepted message to its Orca chat: records it before the first
//! attempt, tries again until Orca takes it, and shows the author when it is
//! late. Nobody watches the daemon's log, so a message that is only logged as
//! failed is a lost answer.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tokio::time::Instant;

use crate::common::api::DiscordApi;
use crate::common::error::{AppError, ErrorKind};
use crate::common::store::{AskStore, DeliveryEnd, NewDelivery, PendingDelivery};
use crate::common::time::now_rfc3339;

use super::answer_end::AnswerEnd;
use super::ask_answer_mail::AskAnswerMail;
use super::author_role::AuthorRole;
use super::button_reply;
use super::conversation::Conversation;
use super::discord_lookup::read_message;
use super::dropped_message::{DropReason, log_drop};
use super::evidence::{Assessment, Users, assess};
use super::forwarded_message::{ForwardedMessage, LinkedConversation, Origin, ThreadLink, ToldTo};
use super::incoming_message::{IncomingMessage, message_url, parent_id_of, url_in_channel};
use super::judgement::Judgement;
use super::message_reaction::{Change, react};
use super::orca_cli::OrcaCli;
use super::orca_forward::{Arrival, ForwardError, OrcaForward};
use super::pause::Pause;
use super::trigger_event::{Trigger, event_json};

/// Waits between attempts at a message Orca refused; after the last one the
/// message is given up.
const REFUSED_WAITS: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

/// How often and how long Orca is asked again about a try it has not finished.
const UNFINISHED_WAIT: Duration = Duration::from_secs(30);
const MAX_UNFINISHED: usize = 20;

const GIVE_UP_AFTER_SECS: i64 = 24 * 60 * 60;

/// Age at which the author is shown that the message has not arrived, and the
/// bot that it did not just come in.
const LATE_AFTER_SECS: i64 = 60;
const LATE_REACTION: &str = "⚠️";

/// Bounds how long one pass keeps the gateway event loop waiting.
const MAX_ATTEMPTS_PER_PASS: usize = 20;
const MAX_WARNINGS_PER_PASS: usize = 3;

/// What an attempt needs besides the message itself.
pub(super) struct Recipient<'a> {
    pub(super) orca: &'a OrcaForward,
    pub(super) decision_user_ids: &'a HashSet<String>,
    pub(super) ack_reaction: Option<&'a str>,
    pub(super) bot_user_id: &'a str,
}

/// A message that did not arrive in this pass, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Undelivered {
    pub(super) message_id: String,
    pub(super) reason: String,
    /// It is not tried again, and the log already says so.
    pub(super) is_given_up: bool,
}

/// Lost on a restart.
#[derive(Debug, Default)]
struct Attempts {
    /// As the gateway gave it, for the pass right after. A later pass reads the
    /// message again: its author may have changed or deleted it.
    message: Option<IncomingMessage>,
    refused: usize,
    unfinished: usize,
    not_before: Option<Instant>,
    /// Orca did not answer when it got this message. It may be this message
    /// that Orca cannot take, so the others go first next time.
    unanswered: Pause,
    unanswered_at: Option<Instant>,
    /// Orca took it, but the store did not record that yet.
    arrival: Option<Arrival>,
    /// Kept for the next attempt: Orca takes a repeated mail for the same one
    /// only when its text is the same.
    answer_end: Option<AnswerEnd>,
}

pub(super) struct OrcaDelivery<'s, O: OrcaCli> {
    cli: O,
    store: &'s AskStore,
    attempts: HashMap<String, Attempts>,
    /// Orca takes nothing now.
    unreachable: Pause,
    /// Discord does not let messages be read again now.
    unreadable: Pause,
}

enum AttemptError {
    /// Orca is down; every other message would fail the same way.
    Unreachable(String),
    /// Discord is down or asks for a break; every other message that has to be
    /// read again would fail the same way.
    Unreadable {
        reason: String,
        retry_after_ms: Option<u64>,
    },
    Refused(String),
    Unfinished(String),
    /// Another attempt cannot help.
    Final(String),
    /// The author deleted the message.
    Deleted,
}

impl From<AppError> for AttemptError {
    fn from(e: AppError) -> Self {
        AttemptError::Refused(e.message)
    }
}

impl From<ForwardError> for AttemptError {
    fn from(e: ForwardError) -> Self {
        match e {
            ForwardError::Unreachable(reason) => AttemptError::Unreachable(reason),
            ForwardError::Refused(reason) => AttemptError::Refused(reason),
            ForwardError::Unfinished(reason) => AttemptError::Unfinished(reason),
            ForwardError::Final(reason) => AttemptError::Final(reason),
        }
    }
}

impl<'s, O: OrcaCli> OrcaDelivery<'s, O> {
    pub(super) fn new(cli: O, store: &'s AskStore) -> Self {
        Self {
            cli,
            store,
            attempts: HashMap::new(),
            unreachable: Pause::default(),
            unreadable: Pause::default(),
        }
    }

    /// Takes responsibility for `message`. False when it was taken before: the
    /// gateway repeats events after a reconnect.
    pub(super) fn accept(
        &mut self,
        message: &IncomingMessage,
        judgement: &Judgement,
        now: &str,
    ) -> Result<bool, AppError> {
        let judgement_json = serde_json::to_string(judgement)
            .expect("Judgement holds only strings and enums; serialization is infallible");
        let is_new = self.store.accept_delivery(
            &NewDelivery {
                message_id: message.id.clone(),
                channel_id: message.channel_id.clone(),
                guild_id: message.guild_id.clone(),
                conversation_key: judgement.conversation_key(message).to_owned(),
                judgement: judgement_json,
                takes_replies: !judgement.is_unaddressed(),
            },
            now,
        )?;
        if is_new {
            self.attempts.insert(
                message.id.clone(),
                Attempts {
                    message: Some(message.clone()),
                    ..Attempts::default()
                },
            );
        }
        Ok(is_new)
    }

    /// One pass over everything owed, oldest first. A message waits for the
    /// earlier ones of its own conversation, not for other conversations.
    pub(super) async fn deliver_due(
        &mut self,
        api: &impl DiscordApi,
        to: &Recipient<'_>,
        now: &str,
    ) -> Result<Vec<Undelivered>, AppError> {
        let mut undelivered = Vec::new();
        let mut waiting: HashSet<String> = HashSet::new();
        let mut attempts_left = MAX_ATTEMPTS_PER_PASS;
        for delivery in self.in_turn(now)? {
            let id = delivery.message_id.as_str();
            let attempts = self.attempts.get_mut(id);
            let arrival = attempts.as_ref().and_then(|a| a.arrival.clone());
            let in_hand = attempts.and_then(|attempts| attempts.message.take());
            let turn = self.turn_of(&delivery)?;
            let is_read_again = in_hand.is_none() && delivery.ask_id().is_none();
            let must_wait = arrival.is_none()
                && (self.unreachable.is_on() || (is_read_again && self.unreadable.is_on()));
            if delivery.age_secs >= GIVE_UP_AFTER_SECS {
                let reason = "given up: not delivered for a day".to_owned();
                self.give_up(api, to, &delivery, &reason).await?;
                undelivered.push(Undelivered {
                    message_id: id.to_owned(),
                    reason,
                    is_given_up: true,
                });
                continue;
            }
            if attempts_left == 0
                || must_wait
                || waiting.contains(&delivery.conversation_key)
                || waiting.contains(&turn)
                || self.is_waiting(id)
            {
                waiting.insert(id.to_owned());
                waiting.insert(delivery.conversation_key.clone());
                waiting.insert(turn);
                continue;
            }
            attempts_left -= 1;
            let result = match arrival {
                Some(arrival) => Ok(arrival),
                None => self.attempt(api, to, &delivery, in_hand, now).await,
            };
            let mut is_given_up = false;
            let reason = match result {
                Ok(arrival) => {
                    self.arrived(api, to, &delivery, arrival).await?;
                    continue;
                }
                Err(AttemptError::Unreachable(reason)) => {
                    self.unreachable.after_failure();
                    self.let_others_go_first(id);
                    reason
                }
                Err(AttemptError::Unreadable {
                    reason,
                    retry_after_ms,
                }) => {
                    self.unreadable.after_failure_until(retry_after_ms);
                    self.let_others_go_first(id);
                    reason
                }
                Err(AttemptError::Refused(reason)) if self.wait_after_refusal(id) => reason,
                Err(AttemptError::Unfinished(reason)) if self.wait_until_finished(id) => reason,
                Err(
                    AttemptError::Refused(reason)
                    | AttemptError::Unfinished(reason)
                    | AttemptError::Final(reason),
                ) => {
                    let reason = format!("given up: {reason}");
                    self.give_up(api, to, &delivery, &reason).await?;
                    is_given_up = true;
                    reason
                }
                Err(AttemptError::Deleted) => {
                    self.store.end_delivery(id, DeliveryEnd::Deleted)?;
                    self.attempts.remove(id);
                    let reason = DropReason::DeletedBeforeArrival;
                    log_drop(self.store, id, &delivery.channel_id, &reason);
                    continue;
                }
            };
            waiting.insert(id.to_owned());
            waiting.insert(delivery.conversation_key.clone());
            waiting.insert(turn);
            undelivered.push(Undelivered {
                message_id: id.to_owned(),
                reason,
                is_given_up,
            });
        }
        self.warn_late(api, to, now).await?;
        Ok(undelivered)
    }

    /// Everything owed, oldest first, but a message Orca did not answer goes
    /// after the others, together with what has to arrive after it.
    fn in_turn(&self, now: &str) -> Result<Vec<PendingDelivery>, AppError> {
        let mut unanswered_at: HashMap<String, Instant> = HashMap::new();
        let mut deliveries = Vec::new();
        for delivery in self.store.pending_deliveries(now)? {
            let names = [
                delivery.message_id.clone(),
                delivery.conversation_key.clone(),
                self.turn_of(&delivery)?,
            ];
            let own = self
                .attempts
                .get(&delivery.message_id)
                .and_then(|attempts| attempts.unanswered_at);
            let of_earlier = names.iter().filter_map(|name| unanswered_at.get(name));
            let at = of_earlier.copied().max().max(own);
            if let Some(at) = at {
                unanswered_at.extend(names.map(|name| (name, at)));
            }
            deliveries.push((at, delivery));
        }
        deliveries.sort_by_key(|(at, _)| *at);
        Ok(deliveries
            .into_iter()
            .map(|(_, delivery)| delivery)
            .collect())
    }

    /// One chat may have several conversations; what is written to it must still
    /// arrive in order.
    fn turn_of(&self, delivery: &PendingDelivery) -> Result<String, AppError> {
        let key = &delivery.conversation_key;
        Ok(match self.store.thread_chat(key)? {
            Some(chat) => format!("chat:{chat}"),
            None => key.clone(),
        })
    }

    fn is_waiting(&self, message_id: &str) -> bool {
        self.attempts.get(message_id).is_some_and(|attempts| {
            attempts.unanswered.is_on() || attempts.not_before.is_some_and(|at| Instant::now() < at)
        })
    }

    fn let_others_go_first(&mut self, message_id: &str) {
        let attempts = self.attempts.entry(message_id.to_owned()).or_default();
        attempts.unanswered.after_failure();
        attempts.unanswered_at = Some(Instant::now());
    }

    /// False when the message was refused as often as it may be.
    fn wait_after_refusal(&mut self, message_id: &str) -> bool {
        let attempts = self.attempts.entry(message_id.to_owned()).or_default();
        let Some(wait) = REFUSED_WAITS.get(attempts.refused) else {
            return false;
        };
        attempts.refused += 1;
        attempts.not_before = Some(Instant::now() + *wait);
        true
    }

    /// False when Orca was asked about the earlier try as often as it may be.
    fn wait_until_finished(&mut self, message_id: &str) -> bool {
        let attempts = self.attempts.entry(message_id.to_owned()).or_default();
        attempts.unfinished += 1;
        attempts.not_before = Some(Instant::now() + UNFINISHED_WAIT);
        attempts.unfinished <= MAX_UNFINISHED
    }

    async fn arrived(
        &mut self,
        api: &impl DiscordApi,
        to: &Recipient<'_>,
        delivery: &PendingDelivery,
        arrival: Arrival,
    ) -> Result<(), AppError> {
        let recorded = self.store.atomically(|store| {
            arrival.record(store, &now_rfc3339())?;
            store.end_delivery(&delivery.message_id, DeliveryEnd::Delivered)
        });
        if recorded.is_err() {
            let attempts = self.attempts.entry(delivery.message_id.clone());
            attempts.or_default().arrival = Some(arrival);
            return recorded;
        }
        self.attempts.remove(&delivery.message_id);
        let Some(emoji) = to.ack_reaction else {
            return Ok(());
        };
        let (channel, id) = (&delivery.channel_id, delivery.shown_on());
        react(api, Change::Add, channel, id, emoji).await;
        if delivery.warned {
            react(api, Change::Remove, channel, id, LATE_REACTION).await;
        }
        Ok(())
    }

    async fn give_up(
        &mut self,
        api: &impl DiscordApi,
        to: &Recipient<'_>,
        delivery: &PendingDelivery,
        reason: &str,
    ) -> Result<(), AppError> {
        self.store
            .end_delivery(&delivery.message_id, DeliveryEnd::Failed)?;
        self.attempts.remove(&delivery.message_id);
        log_drop(
            self.store,
            &delivery.message_id,
            &delivery.channel_id,
            &DropReason::GivenUp(reason.to_owned()),
        );
        if !delivery.warned {
            self.warn(api, to, delivery).await?;
        }
        Ok(())
    }

    async fn warn_late(
        &self,
        api: &impl DiscordApi,
        to: &Recipient<'_>,
        now: &str,
    ) -> Result<(), AppError> {
        let pending = self.store.pending_deliveries(now)?;
        let late = pending
            .iter()
            .filter(|delivery| !delivery.warned && delivery.age_secs >= LATE_AFTER_SECS);
        for delivery in late.take(MAX_WARNINGS_PER_PASS) {
            self.warn(api, to, delivery).await?;
        }
        Ok(())
    }

    async fn warn(
        &self,
        api: &impl DiscordApi,
        to: &Recipient<'_>,
        delivery: &PendingDelivery,
    ) -> Result<(), AppError> {
        self.store.mark_delivery_warned(&delivery.message_id)?;
        if to.ack_reaction.is_some() {
            react(
                api,
                Change::Add,
                &delivery.channel_id,
                delivery.shown_on(),
                LATE_REACTION,
            )
            .await;
        }
        Ok(())
    }

    async fn attempt(
        &mut self,
        api: &impl DiscordApi,
        to: &Recipient<'_>,
        delivery: &PendingDelivery,
        in_hand: Option<IncomingMessage>,
        now: &str,
    ) -> Result<Arrival, AttemptError> {
        let attempts = self.attempts.get(&delivery.message_id);
        let is_last = attempts.is_some_and(|attempts| attempts.refused == REFUSED_WAITS.len());
        let answer_end = self.answer_end(&delivery.message_id)?;
        if let Some(ask_id) = delivery.ask_id() {
            let arrival = self
                .forward_answer(to, delivery, ask_id, is_last, now, &answer_end)
                .await?;
            self.unreachable.after_success();
            return Ok(arrival);
        }
        let judgement: Judgement = serde_json::from_str(&delivery.judgement)
            .map_err(|e| AttemptError::Final(format!("unreadable judgement: {e}")))?;
        let message = match in_hand {
            Some(message) => message,
            None => {
                let message = read_again(api, delivery).await?;
                self.unreadable.after_success();
                message
            }
        };
        let arrival = self
            .forward(to, &message, &judgement, is_last, now, &answer_end)
            .await?;
        self.unreachable.after_success();
        Ok(arrival)
    }

    fn answer_end(&mut self, message_id: &str) -> Result<AnswerEnd, AppError> {
        let attempts = self.attempts.entry(message_id.to_owned()).or_default();
        if let Some(answer_end) = &attempts.answer_end {
            return Ok(answer_end.clone());
        }
        let answer_end = AnswerEnd::random()?;
        attempts.answer_end = Some(answer_end.clone());
        Ok(answer_end)
    }

    async fn forward(
        &self,
        to: &Recipient<'_>,
        message: &IncomingMessage,
        judgement: &Judgement,
        is_last: bool,
        now: &str,
        answer_end: &AnswerEnd,
    ) -> Result<Arrival, AttemptError> {
        let conversation = judgement.conversation.as_ref();
        let key = judgement.conversation_key(message);
        let chat = self.store.thread_chat(key)?;
        if conversation.is_some() && chat.is_none() && judgement.chat.is_some() {
            return Err(AttemptError::Final(
                "its chat left the thread meanwhile".to_owned(),
            ));
        }
        let users = Users {
            decision_user_ids: to.decision_user_ids,
            bot_user_id: to.bot_user_id,
        };
        let assess_for = |chat| assess(self.store, message, judgement, users, chat);
        let event_for =
            |told: &Assessment| event_json(message, judgement, users, told.linked_by, None);
        let (its_chat, new_chat) = (assess_for(chat.as_deref())?, assess_for(None)?);
        let (its_event, new_event) = (event_for(&its_chat), event_for(&new_chat));
        let message_url = message_url(message);
        let question_url = question_url(message, conversation);
        let until = match conversation {
            Some(Conversation::OpenChannel {
                channel_id,
                question_id,
            }) => self
                .store
                .listening_until(channel_id, question_id, &now_rfc3339())?,
            _ => None,
        };
        let linked = conversation.map(|conversation| LinkedConversation {
            key,
            origin: match conversation {
                Conversation::Thread {} => Origin::Thread,
                Conversation::ReplyTo(_) => Origin::ReplyTo {
                    question_url: &question_url,
                },
                Conversation::OpenChannel { .. } => Origin::OpenChannel {
                    question_url: &question_url,
                    until: until.as_deref(),
                },
            },
            unaddressed: judgement.is_unaddressed(),
        });
        let is_late = judgement.came_late
            || its_chat.is_overtaken
            || self.store.secs_between(&message.timestamp, now)? >= LATE_AFTER_SECS;
        let forwarded = ForwardedMessage {
            trigger_label: judgement.trigger.label(),
            author_username: &message.author.username,
            author_role: AuthorRole::of(&message.author.id, to.decision_user_ids),
            channel_id: &message.channel_id,
            parent_channel_id: parent_id_of(&judgement.placement),
            message_id: &message.id,
            message_url: &message_url,
            is_new_issue: judgement.trigger == Trigger::IssueChannel,
            linked,
            chat: chat.as_deref(),
            thread_link: self.thread_link(message, judgement)?,
            late_since: is_late.then_some(&message.timestamp),
            edited_at: message.edited_timestamp.as_deref(),
            has_text: !message.content.trim().is_empty(),
            attachments: &message.attachments,
            answer_end,
            in_its_chat: ToldTo {
                standing: its_chat.standing,
                open_questions: &its_chat.open_questions,
                event_json: &its_event,
            },
            in_a_new_chat: ToldTo {
                standing: new_chat.standing,
                open_questions: &new_chat.open_questions,
                event_json: &new_event,
            },
        };
        Ok(to.orca.forward(&self.cli, &forwarded, is_last).await?)
    }

    async fn forward_answer(
        &self,
        to: &Recipient<'_>,
        delivery: &PendingDelivery,
        ask_id: &str,
        is_last: bool,
        now: &str,
        answer_end: &AnswerEnd,
    ) -> Result<Arrival, AttemptError> {
        let ask = self.store.get_ask(ask_id)?;
        let Some((ask, answer)) = ask.as_ref().and_then(|ask| Some((ask, ask.answer()?))) else {
            return Err(AttemptError::Final(format!("ask {ask_id} has no answer")));
        };
        let chat = self.store.thread_chat(&delivery.conversation_key)?;
        let users = Users {
            decision_user_ids: to.decision_user_ids,
            bot_user_id: to.bot_user_id,
        };
        let interaction_id = &delivery.message_id;
        let reply =
            button_reply::as_reply(ask, interaction_id, answer.answered_by, to.bot_user_id)?;
        let judgement = button_reply::judged(self.store, ask, interaction_id)?;
        let in_its_chat = assess(self.store, &reply, &judgement, users, chat.as_deref())?;
        let in_a_new_chat = assess(self.store, &reply, &judgement, users, None)?;
        let is_late = in_its_chat.is_overtaken
            || self.store.secs_between(&reply.timestamp, now)? >= LATE_AFTER_SECS;
        let mail = AskAnswerMail {
            ask,
            author_role: AuthorRole::of(answer.answered_by, to.decision_user_ids),
            answer,
            conversation_key: &delivery.conversation_key,
            chat: chat.as_deref(),
            is_from_its_chat: judgement.chat.is_some(),
            interaction_id,
            pressed_at: &reply.timestamp,
            is_late,
            answer_end,
            in_its_chat: &in_its_chat,
            in_a_new_chat: &in_a_new_chat,
        };
        Ok(to.orca.forward(&self.cli, &mail, is_last).await?)
    }

    fn thread_link(
        &self,
        message: &IncomingMessage,
        judgement: &Judgement,
    ) -> Result<ThreadLink, AppError> {
        if parent_id_of(&judgement.placement).is_some()
            && self.store.thread_chat(&message.channel_id)?.is_none()
        {
            return Ok(ThreadLink::Unlinked);
        }
        let is_in_thread_chat = judgement.conversation == Some(Conversation::Thread {});
        if is_in_thread_chat && self.store.is_joined_thread(&message.channel_id)? {
            return Ok(ThreadLink::Joined);
        }
        Ok(ThreadLink::Settled)
    }
}

fn question_url(message: &IncomingMessage, conversation: Option<&Conversation>) -> String {
    match conversation {
        Some(Conversation::ReplyTo(id)) => url_in_channel(message, &message.channel_id, id),
        Some(Conversation::OpenChannel {
            channel_id,
            question_id,
        }) => url_in_channel(message, channel_id, question_id),
        Some(Conversation::Thread {}) | None => String::new(),
    }
}

async fn read_again(
    api: &impl DiscordApi,
    delivery: &PendingDelivery,
) -> Result<IncomingMessage, AttemptError> {
    let PendingDelivery {
        guild_id,
        channel_id,
        message_id,
        ..
    } = delivery;
    read_message(api, guild_id, channel_id, message_id)
        .await
        .map_err(|e| match (e.kind, e.http_status) {
            (_, Some(404)) => AttemptError::Deleted,
            (ErrorKind::Network | ErrorKind::RateLimit, _) | (_, Some(500..)) => {
                AttemptError::Unreadable {
                    reason: e.message,
                    retry_after_ms: e.retry_after_ms,
                }
            }
            _ => AttemptError::Refused(e.message),
        })
}

#[cfg(test)]
mod tests;
