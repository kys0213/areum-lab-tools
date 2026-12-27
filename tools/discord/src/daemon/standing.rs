//! What the receiving chat may take a message for. A message is an answer to
//! that chat only when everything known about it says so; in any other case it
//! is assumed to be one, and settles nothing that is hard to undo.

use super::author_role::AuthorRole;

/// What is known about a message on its way to a chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Evidence {
    pub(super) author_role: AuthorRole,
    pub(super) replies_to: RepliesTo,
    /// Present when only the place says that the message is for the chat: its
    /// channel collects answers, or the author adds to an own message.
    pub(super) known_by_place: Option<OtherMeanings>,
    /// Another chat asked something in the same thread or in the channel
    /// around it, and people may still be answering that.
    pub(super) another_chat_asked: bool,
    /// The chat had the conversation, and had asked what it asked there,
    /// before the message was written.
    pub(super) chat_was_there_first: bool,
    /// Nothing written after it has reached the chat already.
    pub(super) is_newest_there: bool,
    /// The author has not changed it, as far as Discord tells.
    pub(super) is_as_written: bool,
    /// The chat is the one the message was first judged to belong to.
    pub(super) is_judged_chat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RepliesTo {
    /// Not a reply, or one that does not tell whom it is for: to a post of the
    /// bot nobody knows the chat of, or from a message that starts a
    /// conversation with the bot anyway.
    Nobody,
    /// What the same person wrote before.
    ItsAuthor,
    /// What the bot posted from the chat.
    TheChat,
    /// What another person wrote, or something that cannot be seen any more: two
    /// people may be talking to each other.
    SomebodyElse,
}

/// Signs that a message known only by its place is not about the chat's
/// question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OtherMeanings {
    /// About another message: a forward, a reply to anybody but its author, or
    /// a reply to what its author wrote about something else.
    pub(super) refers_elsewhere: bool,
    /// Mentions a user or a role other than the bot.
    pub(super) names_others: bool,
    /// In a thread people had started before the question.
    pub(super) in_older_thread: bool,
    /// The chat was collecting answers to another question as well.
    pub(super) answers_several: bool,
}

impl OtherMeanings {
    fn is_any(self) -> bool {
        self.refers_elsewhere || self.names_others || self.in_older_thread || self.answers_several
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// Somebody who may decide said it to this chat.
    Decision,
    /// The same, but nothing says so except the place and the lack of any other
    /// meaning.
    PlainDecision,
    /// Somebody else said it to this chat.
    Opinion,
    /// It may have been meant for another chat or another question.
    Assumed,
}

pub(super) fn standing(evidence: &Evidence) -> Standing {
    let points_at_one_chat = match evidence.replies_to {
        RepliesTo::TheChat => true,
        RepliesTo::SomebodyElse => false,
        RepliesTo::Nobody | RepliesTo::ItsAuthor => !evidence.another_chat_asked,
    } && !evidence.known_by_place.is_some_and(OtherMeanings::is_any);
    let is_certain = points_at_one_chat
        && evidence.chat_was_there_first
        && evidence.is_newest_there
        && evidence.is_as_written
        && evidence.is_judged_chat;
    match evidence.author_role {
        _ if !is_certain => Standing::Assumed,
        AuthorRole::Decider if evidence.known_by_place.is_some() => Standing::PlainDecision,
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
        known_by_place: None,
        another_chat_asked: false,
        chat_was_there_first: true,
        is_newest_there: true,
        is_as_written: true,
        is_judged_chat: true,
    };

    #[test]
    fn decision_needs_every_condition_at_once() {
        let mut decisions = Vec::new();
        let replies = [
            RepliesTo::Nobody,
            RepliesTo::ItsAuthor,
            RepliesTo::TheChat,
            RepliesTo::SomebodyElse,
        ];
        for (replies_to, bits) in replies
            .into_iter()
            .flat_map(|replies_to| (0..64u8).map(move |bits| (replies_to, bits)))
        {
            let is = |bit: u8| bits & (1 << bit) != 0;
            let evidence = Evidence {
                author_role: if is(0) {
                    AuthorRole::Decider
                } else {
                    AuthorRole::Other
                },
                replies_to,
                known_by_place: None,
                another_chat_asked: is(1),
                chat_was_there_first: is(2),
                is_as_written: is(3),
                is_judged_chat: is(4),
                is_newest_there: is(5),
            };
            if standing(&evidence) == Standing::Decision {
                decisions.push(evidence);
            }
        }

        let addition = Evidence {
            replies_to: RepliesTo::ItsAuthor,
            ..USUAL
        };
        let reply = Evidence {
            replies_to: RepliesTo::TheChat,
            ..USUAL
        };
        let reply_among_several = Evidence {
            another_chat_asked: true,
            ..reply
        };
        assert_eq!(decisions, [USUAL, addition, reply, reply_among_several]);
    }

    /// The usual case in a channel: one question, answered by a plain message.
    #[test]
    fn plain_answer_in_a_channel_decides_unless_it_may_mean_something_else() {
        const PLAIN: OtherMeanings = OtherMeanings {
            refers_elsewhere: false,
            names_others: false,
            in_older_thread: false,
            answers_several: false,
        };
        let of = |known_by_place, usual: Evidence| {
            standing(&Evidence {
                known_by_place: Some(known_by_place),
                ..usual
            })
        };
        assert_eq!(of(PLAIN, USUAL), Standing::PlainDecision);
        let other_author = Evidence {
            author_role: AuthorRole::Other,
            ..USUAL
        };
        assert_eq!(of(PLAIN, other_author), Standing::Opinion);

        let mut other_meanings = Vec::new();
        for bits in 1..16u8 {
            let is = |bit: u8| bits & (1 << bit) != 0;
            other_meanings.push(OtherMeanings {
                refers_elsewhere: is(0),
                names_others: is(1),
                in_older_thread: is(2),
                answers_several: is(3),
            });
        }
        for meanings in other_meanings {
            assert_eq!(of(meanings, USUAL), Standing::Assumed, "{meanings:?}");
        }
        let several_chats = Evidence {
            another_chat_asked: true,
            ..USUAL
        };
        assert_eq!(of(PLAIN, several_chats), Standing::Assumed);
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
                    is_newest_there: false,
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
