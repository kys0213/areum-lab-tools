//! What was decided about a message when it came in. Kept with its delivery,
//! because questions close and new ones open before a later attempt.

use serde::{Deserialize, Serialize};

use super::conversation::Conversation;
use super::incoming_message::{IncomingMessage, Placement};
use super::trigger_event::Trigger;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Judgement {
    pub(super) trigger: Trigger,
    pub(super) placement: Placement,
    pub(super) conversation: Option<Conversation>,
}

impl Judgement {
    /// The id whose recorded chat takes the message; a new conversation gets
    /// one from its first message.
    pub(super) fn conversation_key<'a>(&'a self, message: &'a IncomingMessage) -> &'a str {
        match (&self.conversation, &self.placement) {
            (Some(Conversation::ReplyTo(id)), _) => id,
            (Some(Conversation::OpenChannel { question_id, .. }), _) => question_id,
            (Some(Conversation::Thread { .. }), _) | (None, Placement::Thread { .. }) => {
                &message.channel_id
            }
            (None, Placement::TopLevel) => &message.id,
        }
    }

    /// Whether the message was taken only because its channel is open for
    /// answers.
    pub(super) fn is_assumed(&self) -> bool {
        self.trigger == Trigger::FollowUp
            && matches!(self.conversation, Some(Conversation::OpenChannel { .. }))
    }
}
