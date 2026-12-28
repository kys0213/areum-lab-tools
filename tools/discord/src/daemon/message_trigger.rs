//! Message detection: decides whether a gateway `MESSAGE_CREATE` should fire,
//! then hands the message to each configured target — the `on_message`
//! command (JSON line on stdin) and/or an Orca bot (`on_message_orca`). The
//! daemon knows nothing about what a target does — it only guarantees the
//! filter rules and the payload contract (see
//! `docs/discord-message-trigger.md`).
//!
//! Filter rules: bots (including this bot) never trigger unless listed in
//! `trigger_bots`, in which case they are judged like a person; only the
//! configured channels and their threads count; a bot mention triggers in any
//! of them; a top-level post in an issue channel triggers even
//! without a mention (once, as `issue_channel`), but not the bot's own answer;
//! any other message triggers
//! only when it belongs to a conversation that already has an Orca chat
//! (`follow_up`, forwarded to Orca only): it is in a linked thread, replies to
//! a linked message, or is posted in a channel open for answers or in a thread
//! under it.

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

use crate::common::api::{DiscordApi, REPLY_MESSAGE_TYPE};
use crate::common::error::{AppError, ErrorKind};
use crate::common::store::{AskStore, UnjudgedMessage};
use crate::common::time::now_rfc3339;

use super::catch_up::CatchUp;
use super::conversation::Conversation;
use super::discord_lookup::{ChannelPlacements, read_message};
use super::dropped_message::{DropReason, log_drop, log_unreadable};
use super::evidence::{Users, assess};
use super::hook_runner::HookRunner;
use super::incoming_message::{IncomingMessage, Placement, USER_MESSAGE_TYPES, parent_id_of};
use super::judgement::Judgement;
use super::log::log;
use super::message_reaction::{Change, react};
use super::orca_cli::OrcaCli;
use super::orca_delivery::{OrcaDelivery, Recipient, Undelivered};
use super::pause::Pause;
use super::trigger_event::{Trigger, event_json};
use super::trigger_settings::MessageTriggerSettings;

/// A message that could not be judged for this long is given up.
const GIVE_UP_AFTER_SECS: i64 = 24 * 60 * 60;

/// Bounds how long one pass over unjudged messages keeps the gateway event
/// loop waiting.
const MAX_FAILED_CHANNELS_PER_PASS: usize = 2;

/// Bound how long one pass over missed messages keeps the gateway event loop
/// waiting.
const MAX_MISSED_PAGES_PER_PASS: usize = 5;
const MAX_MISSED_HANDLED_PER_PASS: usize = 5;

/// How a message reached the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Came {
    /// From the gateway, as it was written.
    InTurn,
    /// Read from Discord later; newer messages may have come first.
    Late,
}

/// What came of looking at a message. `Err` in its place means that it could
/// not be judged.
enum Verdict {
    /// It is on record now, if there is an Orca to deliver it to.
    Accepted(Judgement),
    Dropped(DropReason),
    /// It is kept until its channel can be looked up; the error says why.
    Postponed(Option<AppError>),
    /// It was accepted when it came before.
    Repeated,
}

/// How handling a message ended. The log already names one that was dropped,
/// given up or not judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handled {
    Accepted(Trigger),
    Dropped,
    GivenUp,
    NotJudged,
    Postponed,
    Repeated,
}

/// Stateful handler the gateway loop owns: settings, the hook runner, the
/// orca CLI, the store holding thread -> Orca chat mappings, the bot user id
/// learned from READY, and the channel placements.
pub(super) struct MessageTrigger<'s, R: HookRunner, O: OrcaCli> {
    settings: MessageTriggerSettings,
    runner: R,
    delivery: OrcaDelivery<'s, O>,
    store: &'s AskStore,
    bot_user_id: Option<String>,
    placements: ChannelPlacements,
    lookup: Pause,
    catch_up: CatchUp<'s>,
    /// Unlisted channels already reported in the log.
    unlisted_channels: HashSet<String>,
    /// The log already says that the newest message seen is not recorded.
    is_seen_unrecorded: bool,
}

impl<'s, R: HookRunner, O: OrcaCli> MessageTrigger<'s, R, O> {
    pub(super) fn new(
        settings: MessageTriggerSettings,
        runner: R,
        orca_cli: O,
        store: &'s AskStore,
    ) -> Self {
        Self {
            settings,
            runner,
            delivery: OrcaDelivery::new(orca_cli, store),
            store,
            bot_user_id: None,
            placements: ChannelPlacements::default(),
            lookup: Pause::default(),
            catch_up: CatchUp::new(store),
            unlisted_channels: HashSet::new(),
            is_seen_unrecorded: false,
        }
    }

    /// A gateway session started: what was written since the last one ended is
    /// not going to be repeated.
    pub(super) fn session_started(&mut self, bot_user_id: String) -> Result<(), AppError> {
        self.bot_user_id = Some(bot_user_id);
        if self.settings.orca.is_none() {
            return self.catch_up.forget();
        }
        self.catch_up.session_started()
    }

    /// Handles one raw `MESSAGE_CREATE` payload. `Ok(Some(trigger))` means the
    /// hook was started and the message arrived in Orca or waits for an
    /// earlier one or for Orca to come back; `Ok(None)` means that it goes
    /// nowhere now, and the caller has nothing to log; `Err` means the message
    /// will be judged later or at least one target could not be started (the
    /// caller logs it and keeps serving). Targets are independent: one failing
    /// never skips the other.
    pub(super) async fn handle(
        &mut self,
        api: &impl DiscordApi,
        payload: &serde_json::Value,
    ) -> Result<Option<Trigger>, AppError> {
        let Ok(message) = IncomingMessage::deserialize(payload) else {
            log_unreadable(self.store, payload, None);
            return Ok(None);
        };
        let id = message.id.clone();
        let handled = self.handle_message(api, message, Came::InTurn).await;
        if self.settings.orca.is_some() {
            self.saw(&id);
        }
        Ok(match handled? {
            Handled::Accepted(trigger) => Some(trigger),
            Handled::Dropped
            | Handled::GivenUp
            | Handled::NotJudged
            | Handled::Postponed
            | Handled::Repeated => None,
        })
    }

    /// A failure only means that more is read again after the next break. It is
    /// logged once, not for every message.
    fn saw(&mut self, message_id: &str) {
        let recorded = self.catch_up.saw(message_id);
        if let Err(e) = &recorded
            && !self.is_seen_unrecorded
        {
            log!("how far messages were seen is not recorded: {}", e.message);
        }
        self.is_seen_unrecorded = recorded.is_err();
    }

    async fn handle_message(
        &mut self,
        api: &impl DiscordApi,
        message: IncomingMessage,
        came: Came,
    ) -> Result<Handled, AppError> {
        let now = now_rfc3339();
        let judgement = match self.judge(api, &message, came, &now).await {
            Ok(Verdict::Accepted(judgement)) => judgement,
            Ok(Verdict::Dropped(reason)) => {
                if message.is_from_a_bot(self.bot_user_id.as_deref()) {
                    log_drop(self.store, &message.id, &message.channel_id, &reason);
                }
                return Ok(Handled::Dropped);
            }
            Ok(Verdict::Postponed(None)) => return Ok(Handled::Postponed),
            Ok(Verdict::Postponed(Some(e))) => return Err(e),
            Ok(Verdict::Repeated) => return Ok(Handled::Repeated),
            Err(e) => {
                let reason = DropReason::NotJudged(e.kind);
                log_drop(self.store, &message.id, &message.channel_id, &reason);
                return Ok(Handled::NotJudged);
            }
        };
        self.pass_on(api, &message, &judgement, &now).await
    }

    /// Whether the message is for somebody, and for whom. One that is accepted
    /// is on record when this returns.
    async fn judge(
        &mut self,
        api: &impl DiscordApi,
        message: &IncomingMessage,
        came: Came,
        now: &str,
    ) -> Result<Verdict, AppError> {
        let bot_user_id = self.bot_user_id.clone().ok_or_else(|| {
            AppError::new(
                ErrorKind::Internal,
                "MESSAGE_CREATE arrived before READY; bot user id is unknown",
            )
        })?;
        let bot_user_id = bot_user_id.as_str();
        self.link_own_reply(message, bot_user_id)?;
        if let Some(reason) = self.why_own_post_is_dropped(message, bot_user_id)? {
            return Ok(Verdict::Dropped(reason));
        }
        let issue_channels = &self.settings.issue_channels;
        let trigger_bots = &self.settings.trigger_bots;
        let mut conversation =
            Conversation::find(self.store, &self.settings, message, bot_user_id)?;
        let judge = |placement: &Placement, in_conversation: bool| {
            decide(
                message,
                bot_user_id,
                placement,
                issue_channels,
                trigger_bots,
                in_conversation,
            )
        };
        // Everything that publishes in a thread also publishes at top level,
        // so a message that fails the top-level rule fails both and the REST
        // lookup can be skipped, unless its parent channel is open for answers.
        let at_top_level = judge(&Placement::TopLevel, conversation.is_some());
        let is_for_bot = at_top_level.is_ok();
        if let Err(reason) = at_top_level
            && !(judge(&Placement::TopLevel, true).is_ok()
                && Conversation::may_be_in_parent(self.store, &self.settings, &message.timestamp)?)
        {
            return Ok(Verdict::Dropped(reason));
        }
        let placement = match self.placements.known(&message.channel_id) {
            Some(placement) => placement,
            // Its turn comes after the earlier ones of the channel.
            None if self.store.has_unjudged_in(&message.channel_id)? => {
                self.keep_unjudged(message)?;
                return Ok(Verdict::Postponed(None));
            }
            None => match self.placements.look_up(api, &message.channel_id).await {
                Ok(placement) => placement,
                Err(e) => {
                    self.keep_unjudged(message)?;
                    self.lookup.after_failure_until(e.retry_after_ms);
                    return Ok(Verdict::Postponed(Some(AppError {
                        message: format!(
                            "message {} will be judged later: {}",
                            message.id, e.message
                        ),
                        ..e
                    })));
                }
            },
        };
        if !self
            .settings
            .channels
            .hears(&message.channel_id, parent_id_of(&placement))
        {
            if is_for_bot && self.unlisted_channels.insert(message.channel_id.clone()) {
                log!(
                    "ignoring messages for the bot in {}: the channel is not in config \
                     (channels, issue_channels, workdirs); logged once per channel",
                    message.channel_id
                );
            }
            return Ok(Verdict::Dropped(DropReason::UnlistedChannel));
        }
        if let Some(parent) = parent_id_of(&placement)
            && (judge(&placement, conversation.is_some()).is_err()
                || Conversation::is_thread_linked_after(self.store, message)?)
            && matches!(conversation, None | Some(Conversation::Thread {}))
            && let Some(in_parent) = Conversation::find_in_parent(
                self.store,
                &self.settings,
                message,
                parent,
                bot_user_id,
            )?
        {
            conversation = Some(in_parent);
        }
        let trigger = match judge(&placement, conversation.is_some()) {
            Ok(trigger) => trigger,
            Err(reason) => return Ok(Verdict::Dropped(reason)),
        };
        let judgement = Judgement::new(
            self.store,
            message,
            trigger,
            placement,
            conversation,
            came == Came::Late,
        )?;
        if self.settings.orca.is_some() && !self.delivery.accept(message, &judgement, now)? {
            return Ok(Verdict::Repeated);
        }
        Ok(Verdict::Accepted(judgement))
    }

    async fn pass_on(
        &mut self,
        api: &impl DiscordApi,
        message: &IncomingMessage,
        judgement: &Judgement,
        now: &str,
    ) -> Result<Handled, AppError> {
        let bot_user_id = self.bot_user_id.as_deref().unwrap_or_default();
        let mut failures: Vec<String> = self
            .run_hook(message, judgement, bot_user_id)
            .err()
            .into_iter()
            .collect();
        let mut handled = Handled::Accepted(judgement.trigger);
        if self.settings.orca.is_some() {
            for undelivered in self.deliver_due(api, now).await? {
                if undelivered.message_id != message.id {
                    log_undelivered(&undelivered);
                } else if undelivered.is_given_up {
                    handled = Handled::GivenUp;
                } else {
                    failures.push(format!("on_message_orca failed: {}", undelivered.reason));
                }
            }
        } else if failures.is_empty()
            && let Some(emoji) = &self.settings.ack_reaction
        {
            react(api, Change::Add, &message.channel_id, &message.id, emoji).await;
        }
        if !failures.is_empty() {
            return Err(AppError::new(
                ErrorKind::Internal,
                format!("message {}: {}", message.id, failures.join("; ")),
            ));
        }
        Ok(handled)
    }

    fn keep_unjudged(&self, message: &IncomingMessage) -> Result<(), AppError> {
        self.store.keep_unjudged(
            &message.id,
            &message.channel_id,
            &message.guild_id,
            &now_rfc3339(),
        )
    }

    /// Handles the messages whose channel could not be looked up before.
    /// Called periodically; does nothing before READY.
    pub(super) async fn retry_unjudged(
        &mut self,
        api: &impl DiscordApi,
        now: &str,
    ) -> Result<(), AppError> {
        if self.bot_user_id.is_none() || self.lookup.is_on() {
            return Ok(());
        }
        let mut failed_channels = HashSet::new();
        let mut retry_after_ms = None;
        for kept in self.store.unjudged_messages(now)? {
            if failed_channels.len() == MAX_FAILED_CHANNELS_PER_PASS {
                break;
            }
            if failed_channels.contains(&kept.channel_id) {
                continue;
            }
            let id = &kept.message_id;
            if kept.age_secs >= GIVE_UP_AFTER_SECS {
                log_drop(
                    self.store,
                    id,
                    &kept.channel_id,
                    &DropReason::ChannelNotFound,
                );
                self.store.forget_unjudged(id)?;
                continue;
            }
            match self.look_up_again(api, &kept).await {
                Ok(message) => match self.handle_message(api, message, Came::Late).await {
                    Ok(Handled::Accepted(kind)) => {
                        log!("message {id} -> accepted late ({kind:?})");
                    }
                    Ok(Handled::Dropped | Handled::GivenUp | Handled::Repeated) => {}
                    Ok(Handled::NotJudged | Handled::Postponed) => {
                        failed_channels.insert(kept.channel_id);
                        continue;
                    }
                    Err(e) => {
                        log!("message {id} handling failed: {}", e.to_human());
                        if !self.is_in_safe_hands(id) {
                            failed_channels.insert(kept.channel_id);
                            continue;
                        }
                    }
                },
                Err(e) if e.http_status == Some(404) => {
                    log_drop(self.store, id, &kept.channel_id, &DropReason::Gone);
                }
                Err(e) => {
                    log!("message {id} still not judged: {}", e.message);
                    retry_after_ms = retry_after_ms.max(e.retry_after_ms);
                    failed_channels.insert(kept.channel_id);
                    continue;
                }
            }
            self.store.forget_unjudged(id)?;
        }
        if failed_channels.is_empty() {
            self.lookup.after_success();
        } else {
            self.lookup.after_failure_until(retry_after_ms);
        }
        Ok(())
    }

    /// Handles what was written while the daemon was not connected. Called
    /// periodically; does nothing before READY. Only for Orca: without a
    /// delivery on record nothing keeps `on_message` from running twice.
    pub(super) async fn catch_up(&mut self, api: &impl DiscordApi) -> Result<(), AppError> {
        if self.settings.orca.is_none() {
            return self.catch_up.forget();
        }
        if self.bot_user_id.is_none() {
            return Ok(());
        }
        let mut handled = 0;
        for _ in 0..MAX_MISSED_PAGES_PER_PASS {
            let channels = &self.settings.channels;
            let Some(page) = self.catch_up.next_page(api, channels).await? else {
                break;
            };
            for message in &page.messages {
                let id = &message.id;
                match self.handle_message(api, message.clone(), Came::Late).await {
                    Ok(Handled::Accepted(kind)) => {
                        log!("message {id} -> accepted after it was missed ({kind:?})");
                    }
                    Ok(Handled::GivenUp) => {}
                    Ok(Handled::Dropped | Handled::Postponed | Handled::Repeated) => continue,
                    Ok(Handled::NotJudged) => {
                        self.catch_up.try_later();
                        return Ok(());
                    }
                    Err(e) => {
                        log!("missed message {id} handling failed: {}", e.to_human());
                        let is_kept = self.is_in_safe_hands(id)
                            || self.store.has_unjudged_in(&message.channel_id)?;
                        if !is_kept {
                            self.catch_up.try_later();
                            return Ok(());
                        }
                    }
                }
                handled += 1;
                if handled == MAX_MISSED_HANDLED_PER_PASS {
                    return Ok(());
                }
            }
            self.catch_up.finished(&page)?;
        }
        Ok(())
    }

    /// Whether a message whose handling failed needs no second judging: its
    /// delivery is recorded, or only the hook could take it and did not start.
    fn is_in_safe_hands(&self, message_id: &str) -> bool {
        self.settings.orca.is_none() || self.store.has_delivery(message_id).unwrap_or(false)
    }

    /// The message, once the place of its channel is known.
    async fn look_up_again(
        &mut self,
        api: &impl DiscordApi,
        kept: &UnjudgedMessage,
    ) -> Result<IncomingMessage, AppError> {
        let message = read_message(api, &kept.guild_id, &kept.channel_id, &kept.message_id).await?;
        if self.placements.known(&kept.channel_id).is_none() {
            self.placements.look_up(api, &kept.channel_id).await?;
        }
        Ok(message)
    }

    /// Tries again what Orca has not taken yet. Called periodically; does
    /// nothing before READY.
    pub(super) async fn retry_undelivered(
        &mut self,
        api: &impl DiscordApi,
        now: &str,
    ) -> Result<(), AppError> {
        for undelivered in self.deliver_due(api, now).await? {
            log_undelivered(&undelivered);
        }
        Ok(())
    }

    async fn deliver_due(
        &mut self,
        api: &impl DiscordApi,
        now: &str,
    ) -> Result<Vec<Undelivered>, AppError> {
        let (Some(orca), Some(bot_user_id)) = (&self.settings.orca, &self.bot_user_id) else {
            return Ok(Vec::new());
        };
        let to = Recipient {
            orca,
            decision_user_ids: &self.settings.decision_user_ids,
            ack_reaction: self.settings.ack_reaction.as_deref(),
            bot_user_id,
        };
        self.delivery.deliver_due(api, &to, now).await
    }

    /// The bot answers in the channel without naming the chat it answers from,
    /// so its reply to a linked message is linked here; people's replies to
    /// that answer then stay in the chat. A chat named when sending
    /// (`--orca-chat`) wins, whichever of the two records first.
    fn link_own_reply(&self, message: &IncomingMessage, bot_user_id: &str) -> Result<(), AppError> {
        if message.author.id != bot_user_id {
            return Ok(());
        }
        let Some(replied) = message.replied_message_id() else {
            return Ok(());
        };
        match self.store.thread_chat(replied)? {
            Some(chat) => {
                self.store
                    .set_thread_chat_if_absent(&message.id, &chat, &message.timestamp)
            }
            None => Ok(()),
        }
    }

    /// `None` for a post of somebody else, and for an own one judged like a
    /// person's.
    ///
    /// Taken for a new issue, an answer of the bot would be answered again,
    /// without end. Only a post that belongs to no conversation is an issue the
    /// bot opens.
    fn why_own_post_is_dropped(
        &self,
        message: &IncomingMessage,
        bot_user_id: &str,
    ) -> Result<Option<DropReason>, AppError> {
        if message.author.id != bot_user_id {
            return Ok(None);
        }
        if !self.settings.trigger_bots.contains(bot_user_id) {
            return Ok(Some(DropReason::OwnPostNotListed));
        }
        let is_answer_among_issues = self.settings.issue_channels.contains(&message.channel_id)
            && (message.kind == REPLY_MESSAGE_TYPE
                || message.is_marked_answer()
                || self.store.thread_chat(&message.id)?.is_some());
        Ok(is_answer_among_issues.then_some(DropReason::OwnAnswerAmongIssues))
    }

    /// `Err` carries a one-line reason naming the target.
    fn run_hook(
        &self,
        message: &IncomingMessage,
        judgement: &Judgement,
        bot_user_id: &str,
    ) -> Result<(), String> {
        let Some(hook) = &self.settings.hook else {
            return Ok(());
        };
        if judgement.trigger == Trigger::FollowUp {
            return Ok(());
        }
        let not_started = |e: AppError| format!("on_message not started: {}", e.message);
        let cwd = hook
            .workdirs
            .resolve(&message.channel_id, parent_id_of(&judgement.placement))
            .map_err(not_started)?;
        let users = Users {
            decision_user_ids: &self.settings.decision_user_ids,
            bot_user_id,
        };
        let linked_by = assess(
            self.store,
            message,
            judgement,
            users,
            judgement.chat.as_deref(),
        )
        .map_err(not_started)?
        .linked_by;
        let mut line = event_json(message, judgement, users, linked_by, Some(&cwd));
        line.push('\n');
        self.runner
            .run(&hook.argv, Path::new(&cwd), line)
            .map_err(not_started)
    }
}

fn log_undelivered(undelivered: &Undelivered) {
    if undelivered.is_given_up {
        return;
    }
    log!(
        "message {} not delivered to orca: {}",
        undelivered.message_id,
        undelivered.reason
    );
}

/// Whether `content` holds a mention token of the user (`<@id>` or `<@!id>`).
fn names_user(content: &str, user_id: &str) -> bool {
    content.contains(&format!("<@{user_id}>")) || content.contains(&format!("<@!{user_id}>"))
}

/// The filter table. Pure: given the message, the bot's id, where the
/// message lives, and whether it belongs to a conversation with an Orca chat,
/// returns the trigger to publish, or why there is none.
fn decide(
    message: &IncomingMessage,
    bot_user_id: &str,
    placement: &Placement,
    issue_channels: &HashSet<String>,
    trigger_bots: &HashSet<String>,
    in_conversation: bool,
) -> Result<Trigger, DropReason> {
    // A bot (this one included) is judged like a person only when listed.
    if message.is_from_a_bot(Some(bot_user_id)) && !trigger_bots.contains(&message.author.id) {
        return Err(DropReason::BotNotListed);
    }
    if !USER_MESSAGE_TYPES.contains(&message.kind) {
        return Err(DropReason::SystemMessage);
    }
    // Only a direct user mention counts; role and @everyone mentions live in
    // other fields (`mention_roles`, `mention_everyone`) and are ignored.
    // Discord also lists the author of a replied-to message there, so the bot's
    // own post counts only when its text names the bot.
    let mentioned = message.mentions.iter().any(|m| m.id == bot_user_id)
        && (message.author.id != bot_user_id || names_user(&message.content, bot_user_id));
    let trigger = match placement {
        Placement::Thread { .. } if mentioned => Some(Trigger::Mention),
        Placement::Thread { .. } => in_conversation.then_some(Trigger::FollowUp),
        Placement::TopLevel if issue_channels.contains(&message.channel_id) => {
            Some(Trigger::IssueChannel)
        }
        Placement::TopLevel if mentioned => Some(Trigger::Mention),
        Placement::TopLevel => in_conversation.then_some(Trigger::FollowUp),
    };
    trigger.ok_or(DropReason::NotAddressed)
}

#[cfg(test)]
mod tests;
