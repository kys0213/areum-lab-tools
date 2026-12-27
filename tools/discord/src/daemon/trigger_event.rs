//! What a detected message is published as: the trigger and the one-line JSON
//! that `on_message` reads on stdin and the Orca forward embeds.

use serde::{Deserialize, Serialize};

use super::author_role::AuthorRole;
use super::evidence::Users;
use super::incoming_message::{IncomingAttachment, IncomingMessage, message_url, parent_id_of};
use super::judgement::Judgement;

/// Why a message fired the hook — the `trigger` field of the stdin JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Trigger {
    Mention,
    IssueChannel,
    /// A message without a mention in a conversation that already has an Orca
    /// chat. Only the Orca forward sees it; `on_message` never runs for it.
    FollowUp,
}

impl Trigger {
    /// Short Korean label for the Orca chat title.
    pub(super) fn label(self) -> &'static str {
        match self {
            Trigger::Mention => "멘션",
            Trigger::IssueChannel => "이슈 채널",
            Trigger::FollowUp => "후속",
        }
    }
}

/// How the message was matched to its conversation — the `linked_by` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ConversationLink {
    Thread,
    Reply,
    /// Not a reply, but only one chat asks in the channel.
    Channel,
    /// It may have been meant for another chat or another question.
    Assumed,
}

/// The stdin JSON contract for `on_message`. Field names are fixed by the
/// consumer contract — do not rename.
#[derive(Debug, Serialize)]
struct TriggerEvent<'a> {
    trigger: Trigger,
    guild_id: &'a str,
    channel_id: &'a str,
    parent_channel_id: Option<&'a str>,
    is_thread: bool,
    message_id: &'a str,
    message_url: &'a str,
    content: &'a str,
    attachments: &'a [IncomingAttachment],
    author: EventAuthor<'a>,
    author_role: AuthorRole,
    linked_by: Option<ConversationLink>,
    timestamp: &'a str,
    bot_user_id: &'a str,
    message_reference: Option<&'a str>,
    /// Canonical absolute directory the hook was started in; `null` in the
    /// copy forwarded to Orca, which runs no command in a workdir.
    cwd: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct EventAuthor<'a> {
    id: &'a str,
    username: &'a str,
    bot: bool,
}

/// Serializes the payload contract as one JSON line (no trailing newline).
pub(super) fn event_json(
    message: &IncomingMessage,
    judgement: &Judgement,
    users: Users<'_>,
    linked_by: Option<ConversationLink>,
    cwd: Option<&str>,
) -> String {
    let parent_channel_id = parent_id_of(&judgement.placement);
    let message_url = message_url(message);
    let event = TriggerEvent {
        trigger: judgement.trigger,
        guild_id: &message.guild_id,
        channel_id: &message.channel_id,
        parent_channel_id,
        is_thread: parent_channel_id.is_some(),
        message_id: &message.id,
        message_url: &message_url,
        content: &message.content,
        attachments: &message.attachments,
        author: EventAuthor {
            id: &message.author.id,
            username: &message.author.username,
            bot: message.author.bot,
        },
        author_role: AuthorRole::of(&message.author.id, users.decision_user_ids),
        linked_by,
        timestamp: &message.timestamp,
        bot_user_id: users.bot_user_id,
        message_reference: message.replied_message_id(),
        cwd,
    };
    // serde_json escapes the ASCII control characters only.
    escape_line_breaks(
        &serde_json::to_string(&event).expect(
            "TriggerEvent holds only strings, numbers and bools; serialization is infallible",
        ),
    )
}

/// Escapes what some readers treat as a line break or cannot show (NEL, LINE
/// SEPARATOR, …): the author must not be able to end the JSON line and write
/// text that looks like the daemon's. Outside strings JSON has none of them.
pub(super) fn escape_line_breaks(json: &str) -> String {
    let mut escaped = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_line_breaks_are_escaped_and_read_back() {
        let content = "한 줄\u{85}두 줄\u{2028}세 줄\u{2029}\u{7f}끝";
        let json = escape_line_breaks(&serde_json::to_string(content).unwrap());
        assert!(
            json.contains(r"\u0085") && json.contains(r"\u2028"),
            "{json}"
        );
        assert!(json.contains("한 줄"), "{json}");
        assert!(!json.contains(['\u{85}', '\u{2028}', '\u{2029}', '\u{7f}']));
        assert_eq!(serde_json::from_str::<String>(&json).unwrap(), content);
    }
}
