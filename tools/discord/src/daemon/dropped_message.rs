//! The log line about a message that does not reach anybody. All of them are
//! written here: one line for each message and reason, with the ids of the
//! message and its channel.

use std::fmt;

use serde_json::Value;

use crate::common::error::ErrorKind;
use crate::common::store::AskStore;

use super::log::{log, write_line};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DropReason {
    OwnPostNotListed,
    OwnAnswerAmongIssues,
    BotNotListed,
    SystemMessage,
    NotAddressed,
    UnlistedChannel,
    ChannelNotFound,
    /// Deleted, or its channel was, before it could be judged.
    Gone,
    DeletedBeforeArrival,
    GivenUp(String),
    Unreadable,
    NotJudged(ErrorKind),
}

impl DropReason {
    /// Tells reasons apart in the store.
    fn name(&self) -> &'static str {
        match self {
            Self::OwnPostNotListed => "own_post",
            Self::OwnAnswerAmongIssues => "own_answer",
            Self::BotNotListed => "bot",
            Self::SystemMessage => "system",
            Self::NotAddressed => "not_addressed",
            Self::UnlistedChannel => "channel",
            Self::ChannelNotFound => "not_found",
            Self::Gone => "gone",
            Self::DeletedBeforeArrival => "deleted",
            Self::GivenUp(_) => "given_up",
            Self::Unreadable => "unreadable",
            Self::NotJudged(_) => "not_judged",
        }
    }
}

impl fmt::Display for DropReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OwnPostNotListed => "own post, not in trigger_bots",
            Self::OwnAnswerAmongIssues => "own answer in an issue channel",
            Self::BotNotListed => "post of a bot that is not in trigger_bots",
            Self::SystemMessage => "system message",
            Self::NotAddressed => "no mention of the bot and no conversation",
            Self::UnlistedChannel => "its channel is not in config",
            Self::ChannelNotFound => "its channel was not found for a day",
            Self::Gone => "it or its channel does not exist any more",
            Self::DeletedBeforeArrival => "deleted before it arrived",
            Self::GivenUp(reason) => reason,
            Self::Unreadable => "could not be read",
            Self::NotJudged(kind) => {
                return write!(f, "could not be judged: {} error", kind.as_str());
            }
        })
    }
}

/// For a message that is not accepted. One that was accepted when it came
/// before is not dropped, however it would be judged now.
pub(super) fn log_drop(store: &AskStore, message_id: &str, channel_id: &str, reason: &DropReason) {
    if !store.has_delivery(message_id).unwrap_or(false) {
        log_end(store, message_id, channel_id, reason);
    }
}

/// For a message that was accepted and does not arrive, too.
///
/// The line is written before the record: a crash in between repeats the line,
/// the other way round it would be missing. For the same reason a record that
/// cannot be read or written does not keep the line back. That failure is not
/// logged: it would be a second line about the message.
pub(super) fn log_end(store: &AskStore, message_id: &str, channel_id: &str, reason: &DropReason) {
    let is_logged = store.is_drop_logged(message_id, reason.name());
    if is_logged.unwrap_or(false) {
        return;
    }
    let line = format_args!("message {message_id} in {channel_id} -> dropped ({reason})");
    if write_line(line).is_ok() {
        let _ = store.record_logged_drop(message_id, reason.name());
    }
}

/// For a message in Discord's JSON that does not have the expected shape. Only
/// ids are taken from it, or the log could quote what people wrote.
pub(super) fn log_unreadable(store: &AskStore, message: &Value, channel_id: Option<&str>) {
    let id = id_in(message, "id");
    let channel_id = channel_id.or_else(|| id_in(message, "channel_id"));
    match (id, channel_id) {
        (Some(id), Some(channel_id)) => log_drop(store, id, channel_id, &DropReason::Unreadable),
        (id, channel_id) => log!(
            "message {} in {} -> dropped ({})",
            id.unwrap_or(UNKNOWN_ID),
            channel_id.unwrap_or(UNKNOWN_ID),
            DropReason::Unreadable
        ),
    }
}

const UNKNOWN_ID: &str = "<unknown id>";

fn id_in<'a>(json: &'a Value, field: &str) -> Option<&'a str> {
    let id = json.get(field)?.as_str()?;
    id.parse::<u64>().is_ok().then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::stderr::printed;

    #[test]
    fn unreadable_message_is_named_by_the_ids_it_has() {
        let store = AskStore::open_in_memory().unwrap();
        for (message, channel_id, line) in [
            (
                r#"{"id":"5","channel_id":"7","content":"private words"}"#,
                None,
                "message 5 in 7 -> dropped (could not be read)",
            ),
            (
                r#"{"id":"private words"}"#,
                Some("7"),
                "message <unknown id> in 7 -> dropped (could not be read)",
            ),
            (
                r#"{"id":6,"channel_id":"private words"}"#,
                None,
                "message <unknown id> in <unknown id> -> dropped (could not be read)",
            ),
            (
                r#""private words""#,
                None,
                "message <unknown id> in <unknown id> -> dropped (could not be read)",
            ),
        ] {
            let message = serde_json::from_str(message).unwrap();
            let lines = printed(|| log_unreadable(&store, &message, channel_id));
            assert_eq!(lines.len(), 1);
            assert!(lines[0].ends_with(&format!(" daemon: {line}")), "{lines:?}");
        }
    }
}
