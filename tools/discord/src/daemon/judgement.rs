//! What was decided about a message when it came in. Kept with its delivery,
//! because questions close and new ones open before a later attempt.

use serde::{Deserialize, Serialize};

use crate::common::error::AppError;
use crate::common::store::AskStore;

use super::conversation::Conversation;
use super::incoming_message::{IncomingMessage, Placement};
use super::trigger_event::Trigger;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Judgement {
    pub(super) trigger: Trigger,
    pub(super) placement: Placement,
    pub(super) conversation: Option<Conversation>,
    /// The chat of the conversation at that time. `None` while the message that
    /// opens it is on its way.
    pub(super) chat: Option<String>,
    /// False when it was written by a version that did not keep `chat`, nor
    /// everything else that tells whom the message was meant for.
    #[serde(default)]
    pub(super) is_complete: bool,
    /// It was judged after messages people wrote later could have been.
    #[serde(default)]
    pub(super) came_late: bool,
}

impl Judgement {
    pub(super) fn new(
        store: &AskStore,
        message: &IncomingMessage,
        trigger: Trigger,
        placement: Placement,
        conversation: Option<Conversation>,
        came_late: bool,
    ) -> Result<Self, AppError> {
        let mut judgement = Self {
            trigger,
            placement,
            conversation,
            chat: None,
            is_complete: true,
            came_late,
        };
        if judgement.conversation.is_some() {
            judgement.chat = store.thread_chat(judgement.conversation_key(message))?;
        }
        Ok(judgement)
    }

    /// The id whose recorded chat takes the message; a new conversation gets
    /// one from its first message.
    pub(super) fn conversation_key<'a>(&'a self, message: &'a IncomingMessage) -> &'a str {
        match (&self.conversation, &self.placement) {
            (Some(Conversation::ReplyTo(id)), _) => id,
            (Some(Conversation::OpenChannel { question_id, .. }), _) => question_id,
            (Some(Conversation::Thread {}), _) | (None, Placement::Thread { .. }) => {
                &message.channel_id
            }
            (None, Placement::TopLevel) => &message.id,
        }
    }

    /// Whether the message, neither a mention nor a reply, was taken only
    /// because its channel is open for answers.
    pub(super) fn is_unaddressed(&self) -> bool {
        self.trigger == Trigger::FollowUp
            && matches!(self.conversation, Some(Conversation::OpenChannel { .. }))
    }
}
