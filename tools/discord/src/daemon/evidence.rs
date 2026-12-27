//! Collects from the store what is known about a message on its way to a chat,
//! for [`standing`] to weigh. Everything counts as of when the message was
//! written: it may be judged or delivered much later.

use std::collections::HashSet;

use crate::common::error::AppError;
use crate::common::store::AskStore;

use super::author_role::AuthorRole;
use super::conversation::Conversation;
use super::incoming_message::{IncomingMessage, parent_id_of};
use super::judgement::Judgement;
use super::open_questions::OpenQuestions;
use super::standing::{Evidence, Standing, standing};
use super::trigger_event::ConversationLink;

/// The ids that decide who may settle something and who the bot is.
#[derive(Debug, Clone, Copy)]
pub(super) struct Users<'a> {
    pub(super) decision_user_ids: &'a HashSet<String>,
    pub(super) bot_user_id: &'a str,
}

/// What a chat is told about a message besides the message itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Assessment {
    pub(super) standing: Standing,
    pub(super) linked_by: Option<ConversationLink>,
    pub(super) open_questions: OpenQuestions,
}

/// `chat` is the chat the message goes to, `None` for a new one.
pub(super) fn assess(
    store: &AskStore,
    message: &IncomingMessage,
    judgement: &Judgement,
    users: Users<'_>,
    chat: Option<&str>,
) -> Result<Assessment, AppError> {
    let mut places = vec![message.channel_id.as_str()];
    places.extend(parent_id_of(&judgement.placement));
    let mut open_questions = OpenQuestions::in_places(store, message, &places, chat)?;
    let evidence = Evidence {
        author_role: AuthorRole::of(&message.author.id, users.decision_user_ids),
        replies_to_the_chat: replies_to_the_chat(message, judgement, users.bot_user_id),
        another_chat_asked: open_questions.has_other_chats(),
        chat_was_there_first: was_there_first(store, message, judgement, &places, chat)?,
        is_as_written: message.edited_timestamp.is_none(),
        is_judged_chat: match judgement.conversation {
            None => chat.is_none(),
            Some(_) => chat.is_some() && judgement.chat.as_deref() == chat,
        },
    };
    let standing = standing(&evidence);
    if evidence.replies_to_the_chat {
        open_questions.forget_other_chats();
    }
    Ok(Assessment {
        standing,
        linked_by: judgement.conversation.as_ref().map(|conversation| {
            match (standing, conversation) {
                (Standing::Assumed, _) => ConversationLink::Assumed,
                (_, Conversation::Thread) => ConversationLink::Thread,
                (_, Conversation::ReplyTo(_)) => ConversationLink::Reply,
                (_, Conversation::OpenChannel { .. }) => ConversationLink::Channel,
            }
        }),
        open_questions,
    })
}

/// A reply to what somebody else wrote in the conversation names no question.
fn replies_to_the_chat(
    message: &IncomingMessage,
    judgement: &Judgement,
    bot_user_id: &str,
) -> bool {
    matches!(judgement.conversation, Some(Conversation::ReplyTo(_)))
        && message
            .referenced_message
            .as_ref()
            .is_some_and(|replied| replied.author.id == bot_user_id)
}

fn was_there_first(
    store: &AskStore,
    message: &IncomingMessage,
    judgement: &Judgement,
    places: &[&str],
    chat: Option<&str>,
) -> Result<bool, AppError> {
    let (Some(conversation), Some(chat)) = (&judgement.conversation, chat) else {
        return Ok(true);
    };
    let key = judgement.conversation_key(message);
    if store.is_taken_over_since(key, &message.timestamp)?
        || (*conversation == Conversation::Thread
            && Conversation::is_thread_linked_after(store, message)?)
    {
        return Ok(false);
    }
    for place in places {
        if store.has_asked_since(place, chat, &message.id)? {
            return Ok(false);
        }
    }
    Ok(true)
}
