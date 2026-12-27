//! Which conversation with an Orca chat a message belongs to.

use serde::{Deserialize, Serialize};

use crate::common::error::AppError;
use crate::common::store::AskStore;

use super::incoming_message::IncomingMessage;
use super::trigger_event::ConversationLink;
use super::trigger_settings::MessageTriggerSettings;

/// How a message belongs to a conversation that already has an Orca chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Conversation {
    /// Posted in a linked thread. `shared`: another chat asked there, or in
    /// the channel around a thread that was only joined, so the message may be
    /// meant for that one.
    Thread { shared: bool },
    /// A Discord reply to the linked message with this id.
    ReplyTo(String),
    /// Posted, without replying, in a channel or thread that is open for
    /// answers or in a thread under it; matched to the newest question.
    OpenChannel {
        channel_id: String,
        question_id: String,
    },
}

impl Conversation {
    pub(super) fn link(&self) -> ConversationLink {
        match self {
            Conversation::Thread { shared: false } => ConversationLink::Thread,
            Conversation::ReplyTo(_) => ConversationLink::Reply,
            Conversation::Thread { shared: true } | Conversation::OpenChannel { .. } => {
                ConversationLink::Assumed
            }
        }
    }

    /// The linked conversation `message` belongs to, most explicit link
    /// first. Without `on_message_orca` there is no conversation to continue.
    /// The bot's own posts belong to none, or a chat would be answering itself.
    /// Questions count by when the message was written, before it and still
    /// open: it may be judged much later.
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
        let open = Self::in_open_channel(store, settings, &message.channel_id, message)?;
        if !is_conversation(store, &message.channel_id)? {
            return Ok(open);
        }
        // `None` while the message that opens the conversation is on its way.
        let thread_chat = store.thread_chat(&message.channel_id)?;
        // In a thread, the chat that asked last gets what people write next. The
        // thread's own chat does not have to listen for that.
        if let Some(Conversation::OpenChannel { question_id, .. }) = &open
            && store
                .open_questions(&message.channel_id, &message.timestamp, &message.id)?
                .into_iter()
                .find(|asked| {
                    asked.question_id == *question_id
                        || Some(&asked.chat_id) == thread_chat.as_ref()
                })
                .is_some_and(|last| Some(last.chat_id) != thread_chat)
        {
            return Ok(open);
        }
        let shared = Self::is_thread_linked_after(store, message)?
            || store.has_question_of_another_chat(
                &message.channel_id,
                thread_chat.as_deref(),
                &message.timestamp,
                &message.id,
            )?;
        Ok(Some(Conversation::Thread { shared }))
    }

    /// Whether a chat took the thread only after `message` was written in it,
    /// so the message was not meant for that chat.
    pub(super) fn is_thread_linked_after(
        store: &AskStore,
        message: &IncomingMessage,
    ) -> Result<bool, AppError> {
        store.is_linked_after(&message.channel_id, &message.id, &message.timestamp)
    }

    /// The newest question `channel_id` collects answers for. An issue channel
    /// collects none: a top-level post there is a new issue.
    fn in_open_channel(
        store: &AskStore,
        settings: &MessageTriggerSettings,
        channel_id: &str,
        message: &IncomingMessage,
    ) -> Result<Option<Self>, AppError> {
        if settings.issue_channels.contains(channel_id) {
            return Ok(None);
        }
        Ok(store
            .listened_question(channel_id, &message.timestamp, &message.id)?
            .map(|question_id| Conversation::OpenChannel {
                channel_id: channel_id.to_owned(),
                question_id,
            }))
    }

    /// Like [`Self::find`] for a thread that was linked to nothing when
    /// `message` was written: people also answer in a thread they opened themselves under the open channel.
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
        Self::in_open_channel(store, settings, parent_channel_id, message)
    }

    /// People who opened a thread themselves may answer any question of the
    /// channel in it, whichever chat has joined it since.
    pub(super) fn in_thread_under(
        self,
        store: &AskStore,
        settings: &MessageTriggerSettings,
        message: &IncomingMessage,
        parent_channel_id: &str,
    ) -> Result<Self, AppError> {
        if self != (Conversation::Thread { shared: false })
            || settings.issue_channels.contains(parent_channel_id)
            || !store.is_joined_thread(&message.channel_id)?
        {
            return Ok(self);
        }
        let shared = store.has_question_of_another_chat(
            parent_channel_id,
            store.thread_chat(&message.channel_id)?.as_deref(),
            &message.timestamp,
            &message.id,
        )?;
        Ok(Conversation::Thread { shared })
    }

    /// Whether looking up the channel's parent could turn up a conversation.
    /// Saves a REST call per channel while nothing is being collected. A
    /// channel listed in config may be a thread, so it is looked up too.
    pub(super) fn may_be_in_parent(
        store: &AskStore,
        settings: &MessageTriggerSettings,
        at: &str,
    ) -> Result<bool, AppError> {
        Ok(settings.orca.is_some() && store.is_any_channel_open(at)?)
    }
}

/// Whether `id` has a chat, or will get one when its message arrives.
fn is_conversation(store: &AskStore, id: &str) -> Result<bool, AppError> {
    Ok(store.thread_chat(id)?.is_some() || store.is_undelivered_conversation(id)?)
}
