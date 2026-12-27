//! Message detection: decides whether a gateway `MESSAGE_CREATE` should fire,
//! then hands the message to each configured target — the `on_message`
//! command (JSON line on stdin) and/or an Orca bot (`on_message_orca`). The
//! daemon knows nothing about what a target does — it only guarantees the
//! filter rules and the payload contract (see
//! `docs/discord-message-trigger.md`).
//!
//! Filter rules: bots (including this bot) never trigger unless listed in
//! `trigger_bots`, in which case they are judged like a person; a bot mention
//! triggers anywhere; a top-level post in an issue channel triggers even
//! without a mention (once, as `issue_channel`); any other message triggers
//! only when it belongs to a conversation that already has an Orca chat
//! (`follow_up`, forwarded to Orca only): it is in a linked thread, replies to
//! a linked message, or is posted in a channel open for answers.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::common::api::{ChannelInfo, DiscordApi};
use crate::common::config::{Config, resolve_channel};
use crate::common::error::{AppError, ErrorKind};
use crate::common::store::AskStore;
use crate::common::time::now_rfc3339;

use super::hook_runner::HookRunner;
use super::orca_cli::OrcaCli;
use super::orca_forward::{ForwardedMessage, LinkedConversation, OrcaForward, Origin};
use super::workdir::Workdirs;

/// Discord message types a person produces by posting (`DEFAULT`, `REPLY`).
/// System messages (thread created, pins, joins) never trigger.
const USER_MESSAGE_TYPES: [u8; 2] = [0, REPLY_MESSAGE_TYPE];

const REPLY_MESSAGE_TYPE: u8 = 19;

/// Upper bound for the REST channel lookup. The lookup runs on the gateway
/// event loop, so a slow Discord response must not stall every other event.
const CHANNEL_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Upper bound for the ack reaction call. It runs on the gateway event loop
/// after every target has started, so it only delays the next event.
const ACK_REACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Validated message-trigger settings derived from config. Exists only when
/// `on_message` or `on_message_orca` is configured — absence of both is how
/// the feature is disabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MessageTriggerSettings {
    issue_channels: HashSet<String>,
    trigger_bots: HashSet<String>,
    hook: Option<HookTarget>,
    orca: Option<OrcaForward>,
    ack_reaction: Option<String>,
}

/// `on_message` argv and where it runs. Workdirs belong to the hook only.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HookTarget {
    argv: Vec<String>,
    workdirs: Workdirs,
}

impl MessageTriggerSettings {
    /// `Ok(None)` when neither `on_message` nor `on_message_orca` is set
    /// (feature off). Issue-channel aliases resolve through `channels` the
    /// same way `send`/`read` do. An empty `on_message` array, an
    /// `on_message` without any working directory setting, or an invalid
    /// `on_message_orca` cannot be executed, so each fails fast, as does a
    /// `trigger_bots` entry that is not a numeric user id.
    pub(crate) fn from_config(config: &Config) -> Result<Option<Self>, AppError> {
        if config.on_message.is_none() && config.on_message_orca.is_none() {
            return Ok(None);
        }
        if let Some(bad) = config
            .trigger_bots
            .iter()
            .find(|id| id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(AppError::new(
                ErrorKind::Config,
                format!("trigger_bots entries must be numeric bot user ids, got {bad:?}"),
            ));
        }
        if config
            .ack_reaction
            .as_deref()
            .is_some_and(|emoji| emoji.trim().is_empty())
        {
            return Err(AppError::new(
                ErrorKind::Config,
                "ack_reaction must be an emoji (e.g. \"👀\") or omitted",
            ));
        }
        let issue_channels = config
            .issue_channels
            .iter()
            .map(|entry| resolve_channel(entry, &config.channels))
            .collect();
        let hook = config
            .on_message
            .as_deref()
            .map(|argv| HookTarget::from_config(argv, config))
            .transpose()?;
        let orca = config
            .on_message_orca
            .as_ref()
            .map(|orca| OrcaForward::from_config(orca, &config.channels))
            .transpose()?;
        Ok(Some(Self {
            issue_channels,
            trigger_bots: config.trigger_bots.iter().cloned().collect(),
            hook,
            orca,
            ack_reaction: config.ack_reaction.clone(),
        }))
    }
}

impl HookTarget {
    fn from_config(argv: &[String], config: &Config) -> Result<Self, AppError> {
        if argv.is_empty() {
            return Err(AppError::new(
                ErrorKind::Config,
                "on_message must be a non-empty argv array, e.g. [\"/path/to/command\"]",
            ));
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let workdirs = Workdirs::from_config(config, home.as_deref())?;
        Ok(Self {
            argv: argv.to_vec(),
            workdirs,
        })
    }
}

/// Why a message fired the hook — the `trigger` field of the stdin JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Trigger {
    Mention,
    IssueChannel,
    /// A message without a mention in a conversation that already has an Orca
    /// chat. Only the Orca forward sees it; `on_message` never runs for it.
    FollowUp,
}

impl Trigger {
    /// Short Korean label for the Orca chat title.
    fn label(self) -> &'static str {
        match self {
            Trigger::Mention => "멘션",
            Trigger::IssueChannel => "이슈 채널",
            Trigger::FollowUp => "후속",
        }
    }
}

/// How a message belongs to a conversation that already has an Orca chat.
/// Each variant but `Thread` holds the id of the linked message it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Conversation {
    /// Posted in a linked thread.
    Thread,
    /// A Discord reply to a linked message.
    ReplyTo(String),
    /// Posted in a channel or thread that is open for answers to the question.
    OpenChannel(String),
}

/// Where a message lives: a top-level channel or a thread under `parent_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Placement {
    TopLevel,
    Thread { parent_id: String },
}

/// The subset of a Discord message object (gateway `MESSAGE_CREATE`) the
/// trigger reads. Field names are Discord's wire names.
#[derive(Debug, Deserialize)]
struct IncomingMessage {
    id: String,
    channel_id: String,
    guild_id: String,
    #[serde(rename = "type")]
    kind: u8,
    author: IncomingAuthor,
    content: String,
    timestamp: String,
    #[serde(default)]
    mentions: Vec<MentionedUser>,
    #[serde(default)]
    message_reference: Option<IncomingReference>,
}

impl IncomingMessage {
    /// Only a reply (type 19) answers the referenced message; other
    /// references (e.g. a forward) do not.
    fn replied_message_id(&self) -> Option<&str> {
        if self.kind != REPLY_MESSAGE_TYPE {
            return None;
        }
        self.message_reference.as_ref()?.message_id.as_deref()
    }
}

#[derive(Debug, Deserialize)]
struct IncomingAuthor {
    id: String,
    username: String,
    #[serde(default)]
    bot: bool,
}

#[derive(Debug, Deserialize)]
struct MentionedUser {
    id: String,
}

#[derive(Debug, Deserialize)]
struct IncomingReference {
    #[serde(default)]
    message_id: Option<String>,
}

/// The stdin JSON contract for `on_message`. Field names are fixed by the
/// consumer contract — do not rename.
#[derive(Debug, Serialize)]
struct TriggerEvent<'a> {
    trigger: Trigger,
    guild_id: &'a str,
    channel_id: &'a str,
    parent_channel_id: Option<&'a str>,
    is_thread: bool,
    message_id: &'a str,
    message_url: &'a str,
    content: &'a str,
    author: EventAuthor<'a>,
    timestamp: &'a str,
    bot_user_id: &'a str,
    message_reference: Option<&'a str>,
    /// Canonical absolute directory the hook was started in; `null` in the
    /// copy forwarded to Orca, which runs no command in a workdir.
    cwd: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct EventAuthor<'a> {
    id: &'a str,
    username: &'a str,
    bot: bool,
}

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
        let issue_channels = &self.settings.issue_channels;
        let trigger_bots = &self.settings.trigger_bots;
        let conversation = self.conversation(&message, bot_user_id)?;
        // Everything that publishes in a thread also publishes at top level,
        // so a message that fails the top-level rule fails both and the REST
        // lookup can be skipped.
        let top_level = decide(
            &message,
            bot_user_id,
            &Placement::TopLevel,
            issue_channels,
            trigger_bots,
            conversation.is_some(),
        );
        if top_level.is_none() {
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
        let Some(trigger) = decide(
            &message,
            bot_user_id,
            &placement,
            issue_channels,
            trigger_bots,
            conversation.is_some(),
        ) else {
            return Ok(None);
        };
        let failures: Vec<String> = [
            self.run_hook(&message, trigger, &placement, bot_user_id),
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

    /// The linked conversation `message` belongs to, most explicit link
    /// first. Without `on_message_orca` there is no conversation to continue.
    /// The bot's own posts belong to none, or a chat would be answering itself.
    fn conversation(
        &self,
        message: &IncomingMessage,
        bot_user_id: &str,
    ) -> Result<Option<Conversation>, AppError> {
        if self.settings.orca.is_none() || message.author.id == bot_user_id {
            return Ok(None);
        }
        if let Some(replied) = message.replied_message_id()
            && self.store.thread_chat(replied)?.is_some()
        {
            return Ok(Some(Conversation::ReplyTo(replied.to_owned())));
        }
        // A top-level post there is a new issue, not an answer. (A thread has
        // its own id, so it never matches.)
        let question = if self.settings.issue_channels.contains(&message.channel_id) {
            None
        } else {
            self.store
                .listened_question(&message.channel_id, &now_rfc3339())?
        };
        let thread_chat = self.store.thread_chat(&message.channel_id)?;
        let Some(question) = question else {
            return Ok(thread_chat.map(|_| Conversation::Thread));
        };
        // In a thread, the chat that asked last gets what people write next.
        if thread_chat.is_some() && self.store.thread_chat(&question)? == thread_chat {
            return Ok(Some(Conversation::Thread));
        }
        Ok(Some(Conversation::OpenChannel(question)))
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
        let mut line = event_json(message, trigger, placement, bot_user_id, Some(&cwd));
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
        let event_json = event_json(message, trigger, placement, bot_user_id, None);
        let message_url = message_url(message);
        let question_url = match conversation {
            Some(Conversation::ReplyTo(id) | Conversation::OpenChannel(id)) => {
                url_in_same_channel(message, id)
            }
            Some(Conversation::Thread) | None => String::new(),
        };
        let question_url = question_url.as_str();
        let linked = conversation.map(|conversation| match conversation {
            Conversation::Thread => LinkedConversation {
                key: &message.channel_id,
                origin: Origin::Thread,
                assumed: false,
            },
            Conversation::ReplyTo(id) => LinkedConversation {
                key: id,
                origin: Origin::ReplyTo { question_url },
                assumed: false,
            },
            Conversation::OpenChannel(id) => LinkedConversation {
                key: id,
                origin: Origin::OpenChannel { question_url },
                assumed: trigger == Trigger::FollowUp,
            },
        });
        let forwarded = ForwardedMessage {
            trigger_label: trigger.label(),
            author_username: &message.author.username,
            channel_id: &message.channel_id,
            parent_channel_id: parent_id_of(placement),
            message_id: &message.id,
            message_url: &message_url,
            linked,
            event_json: &event_json,
        };
        orca.forward(&self.orca_cli, self.store, &forwarded)
            .await
            .map_err(|e| format!("on_message_orca failed: {}", e.message))
    }
}

fn parent_id_of(placement: &Placement) -> Option<&str> {
    match placement {
        Placement::TopLevel => None,
        Placement::Thread { parent_id } => Some(parent_id.as_str()),
    }
}

fn message_url(message: &IncomingMessage) -> String {
    url_in_same_channel(message, &message.id)
}

fn url_in_same_channel(message: &IncomingMessage, message_id: &str) -> String {
    format!(
        "https://discord.com/channels/{}/{}/{message_id}",
        message.guild_id, message.channel_id
    )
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

/// Classifies a channel. A thread without `parent_id` violates Discord's
/// channel contract, so it is an error rather than a guessed top level.
fn placement_of(info: &ChannelInfo) -> Result<Placement, AppError> {
    if !info.is_thread() {
        return Ok(Placement::TopLevel);
    }
    match &info.parent_id {
        Some(parent_id) => Ok(Placement::Thread {
            parent_id: parent_id.clone(),
        }),
        None => Err(AppError::new(
            ErrorKind::Api,
            format!(
                "thread channel {} (type {}) has no parent_id",
                info.id, info.kind
            ),
        )),
    }
}

/// Serializes the payload contract as one JSON line (no trailing newline).
fn event_json(
    message: &IncomingMessage,
    trigger: Trigger,
    placement: &Placement,
    bot_user_id: &str,
    cwd: Option<&str>,
) -> String {
    let parent_channel_id = parent_id_of(placement);
    let message_url = message_url(message);
    let event = TriggerEvent {
        trigger,
        guild_id: &message.guild_id,
        channel_id: &message.channel_id,
        parent_channel_id,
        is_thread: parent_channel_id.is_some(),
        message_id: &message.id,
        message_url: &message_url,
        content: &message.content,
        author: EventAuthor {
            id: &message.author.id,
            username: &message.author.username,
            bot: message.author.bot,
        },
        timestamp: &message.timestamp,
        bot_user_id,
        message_reference: message
            .message_reference
            .as_ref()
            .and_then(|r| r.message_id.as_deref()),
        cwd,
    };
    // serde_json escapes control characters, so the output never contains a
    // raw newline and stays a single line.
    serde_json::to_string(&event)
        .expect("TriggerEvent holds only strings and bools; serialization is infallible")
}

#[cfg(test)]
mod tests;
