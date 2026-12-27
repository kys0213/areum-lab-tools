//! Which conversation with an Orca chat a message belongs to.

use serde::{Deserialize, Serialize};

use crate::common::error::AppError;
use crate::common::store::AskStore;
use crate::common::time::now_rfc3339;

use super::incoming_message::IncomingMessage;
use super::trigger_event::ConversationLink;
use super::trigger_settings::MessageTriggerSettings;

/// How a message belongs to a conversation that already has an Orca chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Conversation {
    /// Posted in a linked thread.
    Thread,
    /// A Discord reply to the linked message with this id.
    ReplyTo(String),
    /// Posted, without replying, in a channel that is open for answers or in
    /// a thread under it; matched to the newest question.
    OpenChannel {
        channel_id: String,
        question_id: String,
    },
}

impl Conversation {
    pub(super) fn link(&self) -> ConversationLink {
        match self {
            Conversation::Thread => ConversationLink::Thread,
            Conversation::ReplyTo(_) => ConversationLink::Reply,
            Conversation::OpenChannel { .. } => ConversationLink::Assumed,
        }
    }

    /// The linked conversation `message` belongs to, most explicit link
    /// first. Without `on_message_orca` there is no conversation to continue.
    /// The bot's own posts belong to none, or a chat would be answering itself.
    pub(super) fn find(
        store: &AskStore,
        settings: &MessageTriggerSettings,
        message: &IncomingMessage,
        bot_user_id: &str,
    ) -> Result<Option<Self>, AppError> {
        if settings.orca.is_none() || message.author.id == bot_user_id {
            return Ok(None);
        }
        if let Some(replied) = message.replied_message_id()
            && is_conversation(store, replied)?
        {
            return Ok(Some(Conversation::ReplyTo(replied.to_owned())));
        }
        if is_conversation(store, &message.channel_id)? {
            return Ok(Some(Conversation::Thread));
        }
        Self::in_open_channel(store, settings, &message.channel_id)
    }

    /// The newest question `channel_id` collects answers for. An issue channel
    /// collects none: a top-level post there is a new issue.
    fn in_open_channel(
        store: &AskStore,
        settings: &MessageTriggerSettings,
        channel_id: &str,
    ) -> Result<Option<Self>, AppError> {
        if settings.issue_channels.contains(channel_id) {
            return Ok(None);
        }
        Ok(store
            .listened_question(channel_id, &now_rfc3339())?
            .map(|question_id| Conversation::OpenChannel {
                channel_id: channel_id.to_owned(),
                question_id,
            }))
    }

    /// Like [`Self::find`] for a thread that is linked to nothing: people also
    /// answer in a thread they opened themselves under the open channel.
    pub(super) fn find_in_parent(
        store: &AskStore,
        settings: &MessageTriggerSettings,
        message: &IncomingMessage,
        parent_channel_id: &str,
        bot_user_id: &str,
    ) -> Result<Option<Self>, AppError> {
        if settings.orca.is_none() || message.author.id == bot_user_id {
            return Ok(None);
        }
        Self::in_open_channel(store, settings, parent_channel_id)
    }

    /// Whether looking up the channel's parent could turn up a conversation.
    /// Saves a REST call per channel while nothing is being collected.
    pub(super) fn may_be_in_parent(
        store: &AskStore,
        settings: &MessageTriggerSettings,
        channel_id: &str,
    ) -> Result<bool, AppError> {
        Ok(settings.orca.is_some()
            && !settings.channels.hears(channel_id, None)
            && store.is_any_channel_open(&now_rfc3339())?)
    }
}

/// Whether `id` has a chat, or will get one when its message arrives.
fn is_conversation(store: &AskStore, id: &str) -> Result<bool, AppError> {
    Ok(store.thread_chat(id)?.is_some() || store.is_undelivered_conversation(id)?)
}
