use serde::{Deserialize, Serialize};

use crate::common::error::AppError;

/// Abstraction over the Discord REST calls the CLI needs.
///
/// Non-pub + static dispatch (`&impl DiscordApi`) on purpose: keeps the
/// `async_fn_in_trait` lint quiet and lets `command` stay testable with a mock.
pub(crate) trait DiscordApi {
    async fn send_message(&self, req: &SendRequest) -> Result<SentMessage, AppError>;

    async fn get_messages(
        &self,
        channel_id: &str,
        after: Option<&str>,
        limit: u8,
    ) -> Result<Vec<Message>, AppError>;

    async fn create_thread(&self, req: &CreateThreadRequest) -> Result<CreatedThread, AppError>;

    /// Answers a gateway interaction within Discord's 3-second callback window
    /// via `POST /interactions/{id}/{token}/callback`. `payload` is the full
    /// interaction-response object (`{"type": N, "data": {...}}`); the daemon
    /// builds it (UPDATE_MESSAGE / MODAL / ephemeral) so this stays a thin
    /// transport. Success returns no body.
    async fn create_interaction_response(
        &self,
        interaction_id: &str,
        token: &str,
        payload: &serde_json::Value,
    ) -> Result<(), AppError>;

    /// Replaces a message's components via `PATCH /channels/{ch}/messages/{mid}`
    /// with the bot token — used to disable buttons on timeout, where the
    /// interaction token is unavailable (a timed-out ask was never clicked) or
    /// expired. `components` is the replacement components array.
    async fn edit_message_components(
        &self,
        channel_id: &str,
        message_id: &str,
        components: &serde_json::Value,
    ) -> Result<(), AppError>;

    /// Fetches a channel via `GET /channels/{channel_id}` — the daemon's
    /// message trigger uses it to tell a thread from a top-level channel,
    /// which a gateway `MESSAGE_CREATE` payload does not say.
    async fn get_channel(&self, channel_id: &str) -> Result<ChannelInfo, AppError>;

    /// Fetches one message via `GET /channels/{ch}/messages/{mid}`, as Discord
    /// sends it: the daemon reads a message again to deliver it later.
    async fn get_message(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<serde_json::Value, AppError>;

    /// Up to `limit` messages of a channel or thread that are newer than
    /// `after`, as Discord sends them, via `GET /channels/{ch}/messages`.
    async fn messages_after(
        &self,
        channel_id: &str,
        after: &str,
        limit: u8,
    ) -> Result<Vec<serde_json::Value>, AppError>;

    /// The channel with where it is and its last message, via
    /// `GET /channels/{ch}`.
    async fn channel_activity(&self, channel_id: &str) -> Result<ChannelActivity, AppError>;

    /// Every thread of a guild that is not archived and the bot can see, via
    /// `GET /guilds/{guild}/threads/active`.
    async fn active_threads(&self, guild_id: &str) -> Result<Vec<ChannelActivity>, AppError>;

    /// The threads of a channel that were archived last, via
    /// `GET /channels/{ch}/threads/archived/public`.
    async fn archived_threads(&self, channel_id: &str) -> Result<Vec<ChannelActivity>, AppError>;

    /// Adds the bot's own reaction via
    /// `PUT /channels/{ch}/messages/{mid}/reactions/{emoji}/@me`. `emoji` is a
    /// unicode emoji or a custom emoji as `name:id`; the transport encodes it.
    async fn add_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError>;

    /// Removes the bot's own reaction (same path, `DELETE`).
    async fn remove_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError>;
}

/// A file to upload as a message attachment. `bytes` is [`bytes::Bytes`] (an
/// `Arc`-backed buffer) so retrying a multipart send clones a refcount, not the
/// whole payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FilePart {
    pub filename: String,
    pub bytes: bytes::Bytes,
    pub content_type: String,
}

/// Request for `POST /channels/{channel_id}/messages`. Plain struct (not a
/// builder) on purpose — follow-up work extends this by adding a field, not by
/// changing the shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SendRequest {
    pub channel_id: String,
    pub content: String,
    /// Message id to reply to in the same channel; `None` sends a plain message.
    pub reply_to: Option<String>,
    /// Files to upload; empty sends a plain JSON message (no multipart body).
    pub files: Vec<FilePart>,
    /// Belongs to a conversation, so the daemon takes it for no new issue.
    pub is_answer: bool,
}

/// Sent as the `nonce` of an answer. Discord repeats it in the gateway event of
/// the message, which may come before the sender has recorded anything.
pub(crate) const ANSWER_NONCE: &str = "discord-cli-answer";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub id: String,
    pub username: String,
    /// Absent on non-bot authors in the Discord payload; absent means false.
    #[serde(default)]
    pub bot: bool,
}

/// A file attached to a message. `id`/`filename`/`size`/`url` are required —
/// a Discord payload missing one of these is an API contract violation, not
/// something to paper over with a default (fail-fast, see `rust-coding.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Attachment {
    pub id: String,
    pub filename: String,
    pub size: u64,
    pub url: String,
    /// Discord may omit this; absent means unknown, not empty string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

/// Discord's message type of a reply. Pins, thread starters, poll results,
/// forwards and channel-follow posts reference a message without replying.
pub(crate) const REPLY_MESSAGE_TYPE: u8 = 19;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireMessage")]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    pub author: Author,
    pub content: String,
    pub timestamp: String,
    pub attachments: Vec<Attachment>,
    /// Id of the message this one replies to; `null` when it is not a reply.
    pub message_reference: Option<String>,
}

/// The message object as Discord sends it.
#[derive(Deserialize)]
struct WireMessage {
    id: String,
    channel_id: String,
    #[serde(rename = "type")]
    kind: u8,
    author: Author,
    content: String,
    timestamp: String,
    /// Absent in a payload means no attachments, not an unknown field.
    #[serde(default)]
    attachments: Vec<Attachment>,
    #[serde(default)]
    message_reference: Option<WireReference>,
}

#[derive(Deserialize)]
struct WireReference {
    #[serde(default)]
    message_id: Option<String>,
}

impl From<WireMessage> for Message {
    fn from(wire: WireMessage) -> Self {
        Self {
            id: wire.id,
            channel_id: wire.channel_id,
            author: wire.author,
            content: wire.content,
            timestamp: wire.timestamp,
            attachments: wire.attachments,
            message_reference: wire
                .message_reference
                .filter(|_| wire.kind == REPLY_MESSAGE_TYPE)
                .and_then(|reference| reference.message_id),
        }
    }
}

/// Result of a successful send; a Discord message object narrowed to what
/// the `send` envelope reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentMessage {
    pub id: String,
    pub channel_id: String,
    pub timestamp: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

/// Request for either `POST /channels/{channel_id}/threads` (no
/// `from_message_id`) or `POST /channels/{channel_id}/messages/{message_id}/threads`
/// (with it). Carries only the fields Discord requires — no optional
/// archive-duration/type fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CreateThreadRequest {
    pub channel_id: String,
    pub name: String,
    /// Message to attach the thread to; `None` creates a standalone channel
    /// thread instead.
    pub from_message_id: Option<String>,
}

/// Result of a successful thread creation. A message-derived thread's `id`
/// equals the source message's id per Discord's spec; this struct just
/// carries whatever Discord returns, it does not encode that equality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedThread {
    pub id: String,
    pub name: String,
}

/// A Discord channel object narrowed to what thread detection needs. `kind`
/// is the raw channel type number (`type` on the wire); `parent_id` is the
/// parent channel of a thread, absent or null for many top-level channels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ChannelInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: u8,
    #[serde(default)]
    pub parent_id: Option<String>,
}

/// A channel or thread narrowed to where it is and when it was last written in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct ChannelActivity {
    pub id: String,
    #[serde(default)]
    pub guild_id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Stays when that message is deleted.
    #[serde(default)]
    pub last_message_id: Option<String>,
}

/// Channel types that are threads (announcement, public, private).
const THREAD_CHANNEL_TYPES: [u8; 3] = [10, 11, 12];

impl ChannelInfo {
    pub(crate) fn is_thread(&self) -> bool {
        THREAD_CHANNEL_TYPES.contains(&self.kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_activity_reads_a_channel_nobody_wrote_in() {
        let json = r#"{"id":"1","type":0,"guild_id":"2","parent_id":null,"last_message_id":null}"#;
        let channel: ChannelActivity = serde_json::from_str(json).unwrap();
        assert_eq!(channel.guild_id.as_deref(), Some("2"));
        assert_eq!((channel.parent_id, channel.last_message_id), (None, None));
    }

    #[test]
    fn channel_info_deserializes_thread_with_parent() {
        let json = r#"{"id": "t1", "type": 11, "parent_id": "c1", "name": "x"}"#;
        let info: ChannelInfo = serde_json::from_str(json).unwrap();
        assert_eq!(info.kind, 11);
        assert_eq!(info.parent_id.as_deref(), Some("c1"));
    }

    #[test]
    fn channel_info_deserializes_without_parent_id() {
        let info: ChannelInfo = serde_json::from_str(r#"{"id": "c1", "type": 0}"#).unwrap();
        assert_eq!(info.parent_id, None);
    }

    #[test]
    fn message_deserializes_with_empty_content() {
        let json = r#"{
            "id": "10",
            "channel_id": "chan",
            "type": 0,
            "author": {"id": "u1", "username": "alice", "bot": false},
            "content": "",
            "timestamp": "2024-01-01T00:00:00Z"
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert_eq!(message.content, "");
    }

    #[test]
    fn author_bot_defaults_to_false_when_field_is_absent() {
        let json = r#"{"id": "u1", "username": "alice"}"#;
        let author: Author = serde_json::from_str(json).unwrap();
        assert!(!author.bot);
    }

    #[test]
    fn message_with_absent_author_bot_field_deserializes() {
        let json = r#"{
            "id": "10",
            "channel_id": "chan",
            "type": 0,
            "author": {"id": "u1", "username": "alice"},
            "content": "hi",
            "timestamp": "2024-01-01T00:00:00Z"
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert!(!message.author.bot);
    }

    #[test]
    fn attachment_deserializes_with_content_type() {
        let json = r#"{
            "id": "a1",
            "filename": "photo.png",
            "size": 1024,
            "url": "https://cdn.discordapp.com/attachments/1/a1/photo.png",
            "content_type": "image/png"
        }"#;
        let attachment: Attachment = serde_json::from_str(json).unwrap();
        assert_eq!(attachment.content_type.as_deref(), Some("image/png"));
    }

    #[test]
    fn attachment_deserializes_without_content_type() {
        let json = r#"{
            "id": "a1",
            "filename": "photo.png",
            "size": 1024,
            "url": "https://cdn.discordapp.com/attachments/1/a1/photo.png"
        }"#;
        let attachment: Attachment = serde_json::from_str(json).unwrap();
        assert_eq!(attachment.content_type, None);
    }

    #[test]
    fn attachment_deserialize_fails_when_size_is_missing() {
        let json = r#"{
            "id": "a1",
            "filename": "photo.png",
            "url": "https://cdn.discordapp.com/attachments/1/a1/photo.png"
        }"#;
        let result: Result<Attachment, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn attachment_deserialize_fails_when_url_is_missing() {
        let json = r#"{
            "id": "a1",
            "filename": "photo.png",
            "size": 1024
        }"#;
        let result: Result<Attachment, _> = serde_json::from_str(json);
        assert!(result.is_err());
    }

    #[test]
    fn attachment_serialize_omits_content_type_key_when_none() {
        let attachment = Attachment {
            id: "a1".into(),
            filename: "photo.png".into(),
            size: 1024,
            url: "https://cdn.discordapp.com/attachments/1/a1/photo.png".into(),
            content_type: None,
        };
        let json = serde_json::to_string(&attachment).unwrap();
        assert!(!json.contains("content_type"));
    }

    #[test]
    fn message_deserializes_with_empty_attachments_when_key_is_absent() {
        let json = r#"{
            "id": "10",
            "channel_id": "chan",
            "type": 0,
            "author": {"id": "u1", "username": "alice", "bot": false},
            "content": "hi",
            "timestamp": "2024-01-01T00:00:00Z"
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert!(message.attachments.is_empty());
    }

    #[test]
    fn only_a_reply_names_the_message_it_references() {
        let reference = r#"{"channel_id":"c1","message_id":"m0"}"#;
        for (kind, reference, expected) in [
            (19, reference, Some("m0")),
            (19, r#"{"channel_id":"c1"}"#, None),
            (19, "null", None),
            (0, reference, None),
            (6, reference, None),
            (21, reference, None),
            (46, reference, None),
        ] {
            let json = format!(
                r#"{{"id":"m1","channel_id":"c1","type":{kind},"author":{{"id":"u1","username":"alice"}},"content":"hi","timestamp":"2026-07-12T00:00:00+00:00","message_reference":{reference}}}"#
            );
            let message: Message = serde_json::from_str(&json).unwrap();
            assert_eq!(
                serde_json::to_value(&message).unwrap()["message_reference"],
                serde_json::json!(expected),
                "type {kind}, {reference}"
            );
        }
    }

    #[test]
    fn message_deserializes_with_populated_attachments() {
        let json = r#"{
            "id": "10",
            "channel_id": "chan",
            "type": 0,
            "author": {"id": "u1", "username": "alice", "bot": false},
            "content": "hi",
            "timestamp": "2024-01-01T00:00:00Z",
            "attachments": [{
                "id": "a1",
                "filename": "photo.png",
                "size": 1024,
                "url": "https://cdn.discordapp.com/attachments/1/a1/photo.png"
            }]
        }"#;
        let message: Message = serde_json::from_str(json).unwrap();
        assert_eq!(message.attachments.len(), 1);
        assert_eq!(message.attachments[0].filename, "photo.png");
    }

    #[test]
    fn sent_message_deserializes_with_empty_attachments_when_key_is_absent() {
        let json = r#"{
            "id": "999",
            "channel_id": "chan1",
            "timestamp": "2024-01-01T00:00:00Z"
        }"#;
        let sent: SentMessage = serde_json::from_str(json).unwrap();
        assert!(sent.attachments.is_empty());
    }

    #[test]
    fn sent_message_deserializes_with_populated_attachments() {
        let json = r#"{
            "id": "999",
            "channel_id": "chan1",
            "timestamp": "2024-01-01T00:00:00Z",
            "attachments": [{
                "id": "a1",
                "filename": "photo.png",
                "size": 1024,
                "url": "https://cdn.discordapp.com/attachments/1/a1/photo.png"
            }]
        }"#;
        let sent: SentMessage = serde_json::from_str(json).unwrap();
        assert_eq!(sent.attachments.len(), 1);
        assert_eq!(sent.attachments[0].filename, "photo.png");
    }
}
