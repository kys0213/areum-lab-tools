//! What the receiving chat may take a message for. A message is an answer to
//! that chat only when everything known about it says so; in any other case it
//! is assumed to be one, and settles nothing that is hard to undo.

use super::author_role::AuthorRole;

/// What is known about a message on its way to a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Evidence {
    pub(super) author_role: AuthorRole,
    /// A Discord reply to something the bot posted from the chat.
    pub(super) replies_to_the_chat: bool,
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
pub(super) enum Standing {
    /// Somebody who may decide said it to this chat.
    Decision,
    /// Somebody else said it to this chat.
    Opinion,
    /// It may have been meant for another chat or another question.
    Assumed,
}

pub(super) fn standing(evidence: &Evidence) -> Standing {
    let points_at_one_chat = evidence.replies_to_the_chat || !evidence.another_chat_asked;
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
        replies_to_the_chat: false,
        another_chat_asked: false,
        chat_was_there_first: true,
        is_as_written: true,
        is_judged_chat: true,
    };

    #[test]
    fn decision_needs_every_condition_at_once() {
        let mut decisions = Vec::new();
        for bits in 0..64u8 {
            let is = |bit: u8| bits & (1 << bit) != 0;
            let evidence = Evidence {
                author_role: if is(0) {
                    AuthorRole::Decider
                } else {
                    AuthorRole::Other
                },
                replies_to_the_chat: is(1),
                another_chat_asked: is(2),
                chat_was_there_first: is(3),
                is_as_written: is(4),
                is_judged_chat: is(5),
            };
            if standing(&evidence) == Standing::Decision {
                decisions.push(evidence);
            }
        }

        let reply = Evidence {
            replies_to_the_chat: true,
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
