//! Collects from the store what is known about a message on its way to a chat,
//! for [`standing`] to weigh. Everything counts as of when the message was
//! written: it may be judged or delivered much later.

use std::collections::HashSet;

use crate::common::error::AppError;
use crate::common::store::AskStore;

use super::author_role::AuthorRole;
use super::conversation::Conversation;
use super::incoming_message::{About, IncomingMessage, parent_id_of};
use super::judgement::Judgement;
use super::open_questions::OpenQuestions;
use super::standing::{Evidence, OtherMeanings, RepliesTo, Standing, standing};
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
    /// Something written after the message has reached the chat already.
    pub(super) is_overtaken: bool,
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
    let replies_to = replies_to(message, judgement, users.bot_user_id);
    let question = match &judgement.conversation {
        Some(Conversation::OpenChannel {
            channel_id,
            question_id,
        }) => Some((channel_id, question_id)),
        _ => None,
    };
    let is_overtaken = is_overtaken(store, message, judgement, chat)?;
    let is_known_by_place = question.is_some() || replies_to == RepliesTo::ItsAuthor;
    let evidence = Evidence {
        author_role: AuthorRole::of(&message.author.id, users.decision_user_ids),
        replies_to,
        known_by_place: is_known_by_place.then_some(OtherMeanings {
            refers_elsewhere: match replies_to {
                RepliesTo::ItsAuthor => {
                    adds_to_something_else(store, message, users.bot_user_id, &places, chat)?
                }
                _ => message.message_reference.is_some(),
            },
            names_others: message.names_others_than(users.bot_user_id),
            in_older_thread: question.is_some_and(|(channel_id, question_id)| {
                *channel_id != message.channel_id && is_older(&message.channel_id, question_id)
            }),
            answers_several: open_questions.had_several_of_mine(),
        }),
        another_chat_asked: open_questions.has_other_chats(),
        chat_was_there_first: was_there_first(store, message, judgement, &places, chat)?,
        is_newest_there: !is_overtaken,
        is_as_written: message.edited_timestamp.is_none(),
        is_judged_chat: judgement.is_complete
            && match judgement.conversation {
                None => chat.is_none(),
                Some(_) => chat.is_some() && judgement.chat.as_deref() == chat,
            },
    };
    let standing = standing(&evidence);
    if evidence.replies_to == RepliesTo::TheChat {
        open_questions.forget_other_chats();
    }
    Ok(Assessment {
        standing,
        linked_by: judgement.conversation.as_ref().map(|conversation| {
            match (standing, conversation) {
                (Standing::Assumed, _) => ConversationLink::Assumed,
                (_, Conversation::Thread {}) => ConversationLink::Thread,
                (_, Conversation::ReplyTo(_)) => ConversationLink::Reply,
                (_, Conversation::OpenChannel { .. }) => ConversationLink::Channel,
            }
        }),
        open_questions,
        is_overtaken,
    })
}

/// Whether something written after `message` has reached `chat` already that may
/// be about the same matter: a cancellation must not be followed by the order it
/// cancels. Only answers to questions asked side by side are surely about
/// different ones.
fn is_overtaken(
    store: &AskStore,
    message: &IncomingMessage,
    judgement: &Judgement,
    chat: Option<&str>,
) -> Result<bool, AppError> {
    let key = judgement.conversation_key(message);
    let matter = matter_of(store, judgement, &message.channel_id, key)?;
    for newer in store.newer_arrived(&message.id, key, chat)? {
        let Ok(its) = serde_json::from_str::<Judgement>(&newer.judgement) else {
            return Ok(true);
        };
        let its_matter = matter_of(store, &its, &newer.channel_id, &newer.conversation_key)?;
        if matter.is_none() || its_matter.is_none() || matter == its_matter {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The question asked in a channel that an answer in `channel_id` belongs to. A
/// question asked in the thread of another one belongs to that one. `None` when
/// the answer names no question, or its thread was not started from one.
fn matter_of(
    store: &AskStore,
    judgement: &Judgement,
    channel_id: &str,
    key: &str,
) -> Result<Option<String>, AppError> {
    let names_a_question = matches!(
        judgement.conversation,
        Some(Conversation::Thread {} | Conversation::ReplyTo(_))
    ) && store.question_place(key)?.is_some();
    if !names_a_question {
        return Ok(None);
    }
    let (question, channel) = match parent_id_of(&judgement.placement) {
        Some(parent) => (channel_id, parent),
        None => (key, channel_id),
    };
    let is_asked_there = store.question_place(question)?.as_deref() == Some(channel);
    Ok(is_asked_there.then(|| question.to_owned()))
}

/// Whether the own message that `message` replies to may have been about
/// anything but what `chat` asked in `places`.
fn adds_to_something_else(
    store: &AskStore,
    message: &IncomingMessage,
    bot_user_id: &str,
    places: &[&str],
    chat: Option<&str>,
) -> Result<bool, AppError> {
    let (Some(earlier_id), Some(earlier)) =
        (message.replied_message_id(), &message.referenced_message)
    else {
        return Ok(true);
    };
    if earlier.may_name_others_than(bot_user_id) {
        return Ok(true);
    }
    let mut posts = Vec::new();
    for place in places {
        posts.extend(store.open_questions(place, &message.timestamp, &message.id)?);
    }
    posts.retain(|post| Some(post.chat_id.as_str()) == chat);
    let was_there_before_a_question = posts
        .iter()
        .any(|post| !post.is_answer && is_older(earlier_id, &post.question_id));
    Ok(was_there_before_a_question
        || match earlier.about() {
            About::ItsOwnText => false,
            About::Message(id) => posts.iter().all(|post| post.question_id != id),
            About::Unknown => true,
        })
}

/// Ids are decimal snowflakes, and a thread has one from when it was started:
/// the shorter or lexicographically smaller one is older.
fn is_older(id: &str, than: &str) -> bool {
    (id.len(), id) < (than.len(), than)
}

fn replies_to(message: &IncomingMessage, judgement: &Judgement, bot_user_id: &str) -> RepliesTo {
    let Some(conversation) = &judgement.conversation else {
        return RepliesTo::Nobody;
    };
    if message.replied_message_id().is_none() {
        return RepliesTo::Nobody;
    }
    let replied = message.referenced_message.as_ref();
    match (replied.map(|replied| &replied.author.id), conversation) {
        (Some(id), Conversation::ReplyTo(_)) if id == bot_user_id => RepliesTo::TheChat,
        (Some(id), _) if id == bot_user_id => RepliesTo::Nobody,
        (Some(id), _) if *id == message.author.id => RepliesTo::ItsAuthor,
        _ => RepliesTo::SomebodyElse,
    }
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
        || (*conversation == Conversation::Thread {}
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::incoming_message::Placement;
    use super::super::trigger_event::Trigger;
    use super::*;

    const EARLIER: &str = "2026-12-01T10:00:00Z";
    const WRITTEN: &str = "2026-12-01T12:00:00Z";
    const LATER: &str = "2099-01-01T00:00:00Z";

    /// How the decider's "yes", message 110 in thread t7, stands with `chat`
    /// when it was judged to be for `judged` in `conversation`.
    fn standing_of_yes(
        store: &AskStore,
        conversation: Option<Conversation>,
        judged: Option<&str>,
        chat: Option<&str>,
    ) -> Standing {
        let message: IncomingMessage = serde_json::from_value(json!({
            "id": "110", "channel_id": "t7", "guild_id": "g1", "type": 0,
            "author": {"id": "11", "username": "u"},
            "content": "yes", "timestamp": WRITTEN,
        }))
        .unwrap();
        let judgement = Judgement {
            trigger: Trigger::FollowUp,
            placement: Placement::Thread {
                parent_id: "c1".to_owned(),
            },
            conversation,
            chat: judged.map(str::to_owned),
            is_complete: true,
            came_late: false,
        };
        let users = Users {
            decision_user_ids: &HashSet::from(["11".to_owned()]),
            bot_user_id: "999",
        };
        assess(store, &message, &judgement, users, chat)
            .unwrap()
            .standing
    }

    #[test]
    fn message_is_a_decision_only_for_the_chat_it_was_judged_for() {
        let thread = Some(Conversation::Thread {});
        let cases = [
            (&None, None, None, Standing::Decision),
            (&None, None, Some("chat-a"), Standing::Assumed),
            (&thread, Some("chat-a"), Some("chat-a"), Standing::Decision),
            (&thread, Some("chat-a"), Some("chat-b"), Standing::Assumed),
            (&thread, Some("chat-a"), None, Standing::Assumed),
            (&thread, None, Some("chat-a"), Standing::Assumed),
            (&thread, None, None, Standing::Assumed),
        ];
        for (conversation, judged, chat, expected) in cases {
            let store = AskStore::open_in_memory().unwrap();
            let got = standing_of_yes(&store, conversation.clone(), judged, chat);
            assert_eq!(got, expected, "{conversation:?} {judged:?} {chat:?}");
        }
    }

    #[test]
    fn answer_of_the_chat_makes_an_earlier_message_unclear_only_when_it_linked_the_thread() {
        for (asked_before, expected) in [(true, Standing::Decision), (false, Standing::Assumed)] {
            let store = AskStore::open_in_memory().unwrap();
            if asked_before {
                store.set_thread_chat("101", "chat-a", EARLIER).unwrap();
                store.note_question("t7", "101", LATER, None).unwrap();
            }
            store.join_thread("t7", "chat-a", LATER).unwrap();
            store.set_thread_chat("120", "chat-a", LATER).unwrap();
            store.note_answer("t7", "120", LATER).unwrap();

            let chat = Some("chat-a");
            let got = standing_of_yes(&store, Some(Conversation::Thread {}), chat, chat);

            assert_eq!(got, expected, "asked before: {asked_before}");
        }
    }
}
