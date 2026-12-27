//! What the receiving chat may take a message for. A message is an answer to
//! that chat only when everything known about it says so; in any other case it
//! is assumed to be one, and settles nothing that is hard to undo.

use super::author_role::AuthorRole;

/// What is known about a message on its way to a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Evidence {
    pub(super) author_role: AuthorRole,
    pub(super) replies_to: RepliesTo,
    /// Another chat asked something in the same thread or in the channel
    /// around it, and people may still be answering that.
    pub(super) another_chat_asked: bool,
    /// The chat had the conversation, and had asked what it asked there,
    /// before the message was written.
    pub(super) chat_was_there_first: bool,
    /// The author has not changed it, as far as Discord tells.
    pub(super) is_as_written: bool,
    /// The chat is the one the message was first judged to belong to.
    pub(super) is_judged_chat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RepliesTo {
    /// Not a reply, or one to a post of the bot nobody knows the chat of.
    Nobody,
    /// What the bot posted from the chat.
    TheChat,
    /// What a person wrote, or something that cannot be seen any more: two
    /// people may be talking to each other.
    SomebodyElse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// Somebody who may decide said it to this chat.
    Decision,
    /// Somebody else said it to this chat.
    Opinion,
    /// It may have been meant for another chat or another question.
    Assumed,
}

pub(super) fn standing(evidence: &Evidence) -> Standing {
    let points_at_one_chat = match evidence.replies_to {
        RepliesTo::TheChat => true,
        RepliesTo::SomebodyElse => false,
        RepliesTo::Nobody => !evidence.another_chat_asked,
    };
    let is_certain = points_at_one_chat
        && evidence.chat_was_there_first
        && evidence.is_as_written
        && evidence.is_judged_chat;
    match evidence.author_role {
        _ if !is_certain => Standing::Assumed,
        AuthorRole::Decider => Standing::Decision,
        AuthorRole::Other => Standing::Opinion,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The usual case: a decider answers the only chat that asked.
    const USUAL: Evidence = Evidence {
        author_role: AuthorRole::Decider,
        replies_to: RepliesTo::Nobody,
        another_chat_asked: false,
        chat_was_there_first: true,
        is_as_written: true,
        is_judged_chat: true,
    };

    #[test]
    fn decision_needs_every_condition_at_once() {
        let mut decisions = Vec::new();
        let replies = [
            RepliesTo::Nobody,
            RepliesTo::TheChat,
            RepliesTo::SomebodyElse,
        ];
        for (replies_to, bits) in replies
            .into_iter()
            .flat_map(|replies_to| (0..32u8).map(move |bits| (replies_to, bits)))
        {
            let is = |bit: u8| bits & (1 << bit) != 0;
            let evidence = Evidence {
                author_role: if is(0) {
                    AuthorRole::Decider
                } else {
                    AuthorRole::Other
                },
                replies_to,
                another_chat_asked: is(1),
                chat_was_there_first: is(2),
                is_as_written: is(3),
                is_judged_chat: is(4),
            };
            if standing(&evidence) == Standing::Decision {
                decisions.push(evidence);
            }
        }

        let reply = Evidence {
            replies_to: RepliesTo::TheChat,
            ..USUAL
        };
        let reply_among_several = Evidence {
            another_chat_asked: true,
            ..reply
        };
        assert_eq!(decisions, [USUAL, reply, reply_among_several]);
    }

    #[test]
    fn others_only_give_opinions_and_what_is_unclear_is_assumed_whoever_wrote_it() {
        for author_role in [AuthorRole::Decider, AuthorRole::Other] {
            let clear = Evidence {
                author_role,
                ..USUAL
            };
            let expected = match author_role {
                AuthorRole::Decider => Standing::Decision,
                AuthorRole::Other => Standing::Opinion,
            };
            assert_eq!(standing(&clear), expected);
            let unclear = [
                Evidence {
                    replies_to: RepliesTo::SomebodyElse,
                    ..clear
                },
                Evidence {
                    another_chat_asked: true,
                    ..clear
                },
                Evidence {
                    chat_was_there_first: false,
                    ..clear
                },
                Evidence {
                    is_as_written: false,
                    ..clear
                },
                Evidence {
                    is_judged_chat: false,
                    ..clear
                },
            ];
            for evidence in unclear {
                assert_eq!(standing(&evidence), Standing::Assumed, "{evidence:?}");
            }
        }
    }
}
