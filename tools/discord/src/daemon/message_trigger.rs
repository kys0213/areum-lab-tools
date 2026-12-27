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
//! without a mention (once, as `issue_channel`); any other message triggers
//! only when it belongs to a conversation that already has an Orca chat
//! (`follow_up`, forwarded to Orca only): it is in a linked thread, replies to
//! a linked message, or is posted in a channel open for answers or in a thread
//! under it.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::common::api::DiscordApi;
use crate::common::error::{AppError, ErrorKind};
use crate::common::store::AskStore;
use crate::common::time::now_rfc3339;

use super::author_role::AuthorRole;
use super::conversation::Conversation;
use super::forwarded_message::{ForwardedMessage, LinkedConversation, Origin};
use super::hook_runner::HookRunner;
use super::incoming_message::{
    IncomingMessage, Placement, USER_MESSAGE_TYPES, message_url, parent_id_of, placement_of,
    url_in_channel,
};
use super::open_questions::OpenQuestions;
use super::orca_cli::OrcaCli;
use super::trigger_event::{Trigger, event_json};
use super::trigger_settings::MessageTriggerSettings;

/// Upper bound for the REST channel lookup. The lookup runs on the gateway
/// event loop, so a slow Discord response must not stall every other event.
const CHANNEL_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Upper bound for the ack reaction call. It runs on the gateway event loop
/// after every target has started, so it only delays the next event.
const ACK_REACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Stateful handler the gateway loop owns: settings, the hook runner, the
/// orca CLI, the store holding thread -> Orca chat mappings, the bot user id
/// learned from READY, and a channel-placement cache (a channel's
/// thread-ness and parent never change, so successful lookups are kept for
/// the daemon's lifetime).
pub(super) struct MessageTrigger<'s, R: HookRunner, O: OrcaCli> {
    settings: MessageTriggerSettings,
    runner: R,
    orca_cli: O,
    store: &'s AskStore,
    bot_user_id: Option<String>,
    placements: HashMap<String, Placement>,
    /// Unlisted channels already reported in the log.
    unlisted_channels: HashSet<String>,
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
            orca_cli,
            store,
            bot_user_id: None,
            placements: HashMap::new(),
            unlisted_channels: HashSet::new(),
        }
    }

    pub(super) fn set_bot_user_id(&mut self, id: String) {
        self.bot_user_id = Some(id);
    }

    /// Handles one raw `MESSAGE_CREATE` payload. `Ok(Some(trigger))` means
    /// every configured target was started; `Ok(None)` means the filter
    /// dropped the message; `Err` means the message could not be judged or at
    /// least one target could not be started (the caller logs it and keeps
    /// serving). Targets are independent: one failing never skips the other.
    pub(super) async fn handle(
        &mut self,
        api: &impl DiscordApi,
        payload: &serde_json::Value,
    ) -> Result<Option<Trigger>, AppError> {
        let bot_user_id = self.bot_user_id.as_deref().ok_or_else(|| {
            AppError::new(
                ErrorKind::Internal,
                "MESSAGE_CREATE arrived before READY; bot user id is unknown",
            )
        })?;
        let message: IncomingMessage = serde_json::from_value(payload.clone()).map_err(|e| {
            AppError::new(
                ErrorKind::Api,
                format!("malformed MESSAGE_CREATE payload: {e}"),
            )
        })?;
        self.link_own_reply(&message, bot_user_id)?;
        let issue_channels = &self.settings.issue_channels;
        let trigger_bots = &self.settings.trigger_bots;
        let mut conversation =
            Conversation::find(self.store, &self.settings, &message, bot_user_id)?;
        let judge = |placement: &Placement, in_conversation: bool| {
            decide(
                &message,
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
        let is_for_bot = judge(&Placement::TopLevel, conversation.is_some()).is_some();
        let may_be_answer = !is_for_bot
            && judge(&Placement::TopLevel, true).is_some()
            && Conversation::may_be_in_parent(self.store, &self.settings)?;
        if !is_for_bot && !may_be_answer {
            return Ok(None);
        }
        let placement = match self.placements.get(&message.channel_id) {
            Some(cached) => cached.clone(),
            None => {
                let info = tokio::time::timeout(
                    CHANNEL_LOOKUP_TIMEOUT,
                    api.get_channel(&message.channel_id),
                )
                .await
                .map_err(|_| {
                    AppError::new(
                        ErrorKind::Network,
                        format!(
                            "channel lookup for {} timed out after {CHANNEL_LOOKUP_TIMEOUT:?}, \
                             message {} not published",
                            message.channel_id, message.id
                        ),
                    )
                })?
                .map_err(|e| {
                    AppError::new(
                        e.kind,
                        format!(
                            "channel lookup for {} failed, message {} not published: {}",
                            message.channel_id, message.id, e.message
                        ),
                    )
                })?;
                let placement = placement_of(&info)?;
                self.placements
                    .insert(message.channel_id.clone(), placement.clone());
                placement
            }
        };
        if !self
            .settings
            .channels
            .hears(&message.channel_id, parent_id_of(&placement))
        {
            if is_for_bot && self.unlisted_channels.insert(message.channel_id.clone()) {
                eprintln!(
                    "daemon: ignoring messages for the bot in {}: the channel is not in config \
                     (channels, issue_channels, workdirs); logged once per channel",
                    message.channel_id
                );
            }
            return Ok(None);
        }
        if judge(&placement, conversation.is_some()).is_none()
            && let Some(parent) = parent_id_of(&placement)
        {
            conversation = Conversation::find_in_parent(
                self.store,
                &self.settings,
                &message,
                parent,
                bot_user_id,
            )?;
        }
        let Some(trigger) = judge(&placement, conversation.is_some()) else {
            return Ok(None);
        };
        let failures: Vec<String> = [
            self.run_hook(
                &message,
                trigger,
                &placement,
                bot_user_id,
                conversation.as_ref(),
            ),
            self.forward_to_orca(
                &message,
                trigger,
                &placement,
                bot_user_id,
                conversation.as_ref(),
            )
            .await,
        ]
        .into_iter()
        .filter_map(Result::err)
        .collect();
        if !failures.is_empty() {
            return Err(AppError::new(
                ErrorKind::Internal,
                format!("message {}: {}", message.id, failures.join("; ")),
            ));
        }
        self.acknowledge(api, &message).await;
        Ok(Some(trigger))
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
            Some(chat) => self
                .store
                .set_thread_chat_if_absent(&message.id, &chat, &now_rfc3339()),
            None => Ok(()),
        }
    }

    fn author_role(&self, message: &IncomingMessage) -> AuthorRole {
        AuthorRole::of(&message.author.id, &self.settings.decision_user_ids)
    }

    /// Reacts with `ack_reaction` so the author sees the message was handed
    /// over. Runs after every target took it, so it never delays them; it is a
    /// courtesy, so a failure or timeout is one log line and no retry.
    async fn acknowledge(&self, api: &impl DiscordApi, message: &IncomingMessage) {
        let Some(emoji) = &self.settings.ack_reaction else {
            return;
        };
        let result = tokio::time::timeout(
            ACK_REACTION_TIMEOUT,
            api.add_reaction(&message.channel_id, &message.id, emoji),
        )
        .await;
        let reason = match result {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e.to_human(),
            Err(_) => format!("timed out after {ACK_REACTION_TIMEOUT:?}"),
        };
        eprintln!(
            "daemon: ack reaction on message {} failed: {reason}",
            message.id
        );
    }

    /// `Err` carries a one-line reason naming the target.
    fn run_hook(
        &self,
        message: &IncomingMessage,
        trigger: Trigger,
        placement: &Placement,
        bot_user_id: &str,
        conversation: Option<&Conversation>,
    ) -> Result<(), String> {
        let Some(hook) = &self.settings.hook else {
            return Ok(());
        };
        if trigger == Trigger::FollowUp {
            return Ok(());
        }
        let not_started = |e: AppError| format!("on_message not started: {}", e.message);
        let cwd = hook
            .workdirs
            .resolve(&message.channel_id, parent_id_of(placement))
            .map_err(not_started)?;
        let mut line = event_json(
            message,
            trigger,
            self.author_role(message),
            conversation.map(Conversation::link),
            placement,
            bot_user_id,
            Some(&cwd),
        );
        line.push('\n');
        self.runner
            .run(&hook.argv, Path::new(&cwd), line)
            .map_err(not_started)
    }

    /// `Err` carries a one-line reason naming the target.
    async fn forward_to_orca(
        &self,
        message: &IncomingMessage,
        trigger: Trigger,
        placement: &Placement,
        bot_user_id: &str,
        conversation: Option<&Conversation>,
    ) -> Result<(), String> {
        let Some(orca) = &self.settings.orca else {
            return Ok(());
        };
        let event_json = event_json(
            message,
            trigger,
            self.author_role(message),
            conversation.map(Conversation::link),
            placement,
            bot_user_id,
            None,
        );
        let message_url = message_url(message);
        let question_url = match conversation {
            Some(Conversation::ReplyTo(id)) => url_in_channel(message, &message.channel_id, id),
            Some(Conversation::OpenChannel {
                channel_id,
                question_id,
            }) => url_in_channel(message, channel_id, question_id),
            Some(Conversation::Thread { .. }) | None => String::new(),
        };
        let question_url = question_url.as_str();
        let linked = conversation.map(|conversation| match conversation {
            Conversation::Thread { shared } => LinkedConversation {
                key: &message.channel_id,
                origin: Origin::Thread { shared: *shared },
                assumed: false,
            },
            Conversation::ReplyTo(id) => LinkedConversation {
                key: id,
                origin: Origin::ReplyTo { question_url },
                assumed: false,
            },
            Conversation::OpenChannel { question_id, .. } => LinkedConversation {
                key: question_id,
                origin: Origin::OpenChannel { question_url },
                assumed: trigger == Trigger::FollowUp,
            },
        });
        let open_questions = self
            .open_questions(message, trigger, placement, conversation)
            .map_err(|e| format!("on_message_orca failed: {}", e.message))?;
        let forwarded = ForwardedMessage {
            trigger_label: trigger.label(),
            author_username: &message.author.username,
            author_role: self.author_role(message),
            channel_id: &message.channel_id,
            parent_channel_id: parent_id_of(placement),
            message_id: &message.id,
            message_url: &message_url,
            linked,
            has_text: !message.content.trim().is_empty(),
            attachments: &message.attachments,
            open_questions: &open_questions,
            event_json: &event_json,
        };
        orca.forward(&self.orca_cli, self.store, &forwarded)
            .await
            .map_err(|e| format!("on_message_orca failed: {}", e.message))
    }

    /// The questions to tell the bot about. A new issue answers none of them.
    fn open_questions(
        &self,
        message: &IncomingMessage,
        trigger: Trigger,
        placement: &Placement,
        conversation: Option<&Conversation>,
    ) -> Result<OpenQuestions, AppError> {
        if trigger == Trigger::IssueChannel {
            return Ok(OpenQuestions::default());
        }
        let channel = parent_id_of(placement).unwrap_or(&message.channel_id);
        let (key, asked_in, is_guessed) = match conversation {
            Some(Conversation::Thread { shared: false }) => {
                (Some(&message.channel_id), channel, false)
            }
            Some(Conversation::Thread { shared: true }) => {
                (Some(&message.channel_id), message.channel_id.as_str(), true)
            }
            Some(Conversation::ReplyTo(id)) => (Some(id), channel, false),
            Some(Conversation::OpenChannel {
                channel_id,
                question_id,
            }) => (Some(question_id), channel_id.as_str(), true),
            None => (None, channel, true),
        };
        let chat = match key {
            Some(key) => self.store.thread_chat(key)?,
            None => None,
        };
        OpenQuestions::in_channel(
            self.store,
            &message.guild_id,
            asked_in,
            chat.as_deref(),
            is_guessed,
        )
    }
}

/// Whether `content` holds a mention token of the user (`<@id>` or `<@!id>`).
fn names_user(content: &str, user_id: &str) -> bool {
    content.contains(&format!("<@{user_id}>")) || content.contains(&format!("<@!{user_id}>"))
}

/// The filter table. Pure: given the message, the bot's id, where the
/// message lives, and whether it belongs to a conversation with an Orca chat,
/// returns the trigger to publish (if any).
fn decide(
    message: &IncomingMessage,
    bot_user_id: &str,
    placement: &Placement,
    issue_channels: &HashSet<String>,
    trigger_bots: &HashSet<String>,
    in_conversation: bool,
) -> Option<Trigger> {
    // A bot (this one included) is judged like a person only when listed.
    let is_bot = message.author.bot || message.author.id == bot_user_id;
    if is_bot && !trigger_bots.contains(&message.author.id) {
        return None;
    }
    if !USER_MESSAGE_TYPES.contains(&message.kind) {
        return None;
    }
    // Only a direct user mention counts; role and @everyone mentions live in
    // other fields (`mention_roles`, `mention_everyone`) and are ignored.
    // Discord also lists the author of a replied-to message there, so the bot's
    // own post counts only when its text names the bot.
    let mentioned = message.mentions.iter().any(|m| m.id == bot_user_id)
        && (message.author.id != bot_user_id || names_user(&message.content, bot_user_id));
    match placement {
        Placement::Thread { .. } if mentioned => Some(Trigger::Mention),
        Placement::Thread { .. } => in_conversation.then_some(Trigger::FollowUp),
        Placement::TopLevel if issue_channels.contains(&message.channel_id) => {
            Some(Trigger::IssueChannel)
        }
        Placement::TopLevel if mentioned => Some(Trigger::Mention),
        Placement::TopLevel => in_conversation.then_some(Trigger::FollowUp),
    }
}

#[cfg(test)]
mod tests;
