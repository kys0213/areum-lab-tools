//! Which conversation with an Orca chat a message belongs to.

use crate::common::error::AppError;
use crate::common::store::AskStore;
use crate::common::time::now_rfc3339;

use super::incoming_message::IncomingMessage;
use super::trigger_event::ConversationLink;
use super::trigger_settings::MessageTriggerSettings;

/// How a message belongs to a conversation that already has an Orca chat.
/// Each variant but `Thread` holds the id of the linked message it answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Conversation {
    /// Posted in a linked thread.
    Thread,
    /// A Discord reply to a linked message.
    ReplyTo(String),
    /// Posted in a channel that is open for answers to the question.
    OpenChannel(String),
}

impl Conversation {
    pub(super) fn link(&self) -> ConversationLink {
        match self {
            Conversation::Thread => ConversationLink::Thread,
            Conversation::ReplyTo(_) => ConversationLink::Reply,
            Conversation::OpenChannel(_) => ConversationLink::Assumed,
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
            && store.thread_chat(replied)?.is_some()
        {
            return Ok(Some(Conversation::ReplyTo(replied.to_owned())));
        }
        if store.thread_chat(&message.channel_id)?.is_some() {
            return Ok(Some(Conversation::Thread));
        }
        // A top-level post there is a new issue, not an answer. (A thread has
        // its own id, so it never matches.)
        if settings.issue_channels.contains(&message.channel_id) {
            return Ok(None);
        }
        Ok(store
            .listened_question(&message.channel_id, &now_rfc3339())?
            .map(Conversation::OpenChannel))
    }
}
