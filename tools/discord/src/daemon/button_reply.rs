//! A button answer as the message it stands for: a reply to the question by
//! whoever pressed. It is weighed exactly like one; the button only makes sure
//! which question it answers.

use crate::common::api::REPLY_MESSAGE_TYPE;
use crate::common::error::AppError;
use crate::common::store::{AskRecord, AskStore};

use super::conversation::Conversation;
use super::incoming_message::{
    IncomingAuthor, IncomingMessage, IncomingReference, Placement, ReferencedMessage,
};
use super::judgement::Judgement;
use super::snowflake;
use super::trigger_event::Trigger;

fn author(id: &str, bot: bool) -> IncomingAuthor {
    IncomingAuthor {
        id: id.to_owned(),
        username: String::new(),
        bot,
    }
}

pub(super) fn as_reply(
    ask: &AskRecord,
    interaction_id: &str,
    answered_by: &str,
    bot_user_id: &str,
) -> Result<IncomingMessage, AppError> {
    Ok(IncomingMessage {
        id: interaction_id.to_owned(),
        channel_id: ask.channel_id.clone(),
        guild_id: String::new(),
        kind: REPLY_MESSAGE_TYPE,
        author: author(answered_by, false),
        content: String::new(),
        timestamp: snowflake::time_of(interaction_id)?,
        edited_timestamp: None,
        mentions: Vec::new(),
        mention_roles: Vec::new(),
        mention_everyone: false,
        attachments: Vec::new(),
        nonce: None,
        message_reference: Some(IncomingReference {
            message_id: Some(ask.ask_id.clone()),
        }),
        referenced_message: Some(ReferencedMessage::by(author(bot_user_id, true))),
    })
}

/// For the chat that asked, `None` when it is gone. A press does not tell the
/// parent of the thread it was made in, so whatever that chat has asked since,
/// anywhere, leaves open what was meant.
pub(super) fn judged(
    store: &AskStore,
    ask: &AskRecord,
    interaction_id: &str,
) -> Result<Judgement, AppError> {
    let chat = store.asking_chat(ask)?;
    let has_asked_since = match &chat {
        Some(chat) => store.has_asked_since(None, chat, interaction_id)?,
        None => false,
    };
    Ok(Judgement {
        trigger: Trigger::FollowUp,
        placement: Placement::TopLevel,
        conversation: Some(Conversation::ReplyTo(ask.ask_id.clone())),
        chat,
        is_complete: !has_asked_since,
        came_late: false,
    })
}
