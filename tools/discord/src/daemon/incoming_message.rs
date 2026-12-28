//! The Discord message a gateway `MESSAGE_CREATE` carries and where it lives,
//! narrowed to what message detection reads.

use serde::{Deserialize, Serialize};

use crate::common::api::{ANSWER_NONCE, ChannelInfo, REPLY_MESSAGE_TYPE};
use crate::common::error::{AppError, ErrorKind};

/// Discord message types a person produces by posting (`DEFAULT`, `REPLY`).
/// System messages (thread created, pins, joins) never trigger.
pub(super) const USER_MESSAGE_TYPES: [u8; 2] = [0, REPLY_MESSAGE_TYPE];

/// The subset of a Discord message object (gateway `MESSAGE_CREATE`) the
/// trigger reads. Field names are Discord's wire names.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct IncomingMessage {
    pub(super) id: String,
    pub(super) channel_id: String,
    pub(super) guild_id: String,
    #[serde(rename = "type")]
    pub(super) kind: u8,
    pub(super) author: IncomingAuthor,
    pub(super) content: String,
    pub(super) timestamp: String,
    #[serde(default)]
    pub(super) edited_timestamp: Option<String>,
    #[serde(default)]
    pub(super) mentions: Vec<MentionedUser>,
    #[serde(default)]
    pub(super) mention_roles: Vec<String>,
    /// It calls `@everyone` or `@here`.
    #[serde(default)]
    pub(super) mention_everyone: bool,
    #[serde(default)]
    pub(super) attachments: Vec<IncomingAttachment>,
    /// What a reply answers or a forward repeats.
    #[serde(default)]
    pub(super) message_reference: Option<IncomingReference>,
    /// Only in the gateway event, as the sender gave it: a string or a number.
    #[serde(default)]
    pub(super) nonce: Option<serde_json::Value>,
    /// The message a reply answers, unless it was deleted.
    #[serde(default)]
    pub(super) referenced_message: Option<ReferencedMessage>,
}

impl IncomingMessage {
    /// Whether it mentions anybody besides the bot. Discord lists the author of
    /// the message a reply answers there too, who may be the same person.
    pub(super) fn names_others_than(&self, bot_user_id: &str) -> bool {
        self.mention_everyone
            || !self.mention_roles.is_empty()
            || self
                .mentions
                .iter()
                .any(|user| user.id != bot_user_id && user.id != self.author.id)
    }

    pub(super) fn is_from_a_bot(&self, own_id: Option<&str>) -> bool {
        self.author.bot || own_id == Some(&self.author.id)
    }

    /// Whether the bot's own CLI sent it as an answer, whatever it looks like.
    pub(super) fn is_marked_answer(&self) -> bool {
        self.nonce.as_ref().and_then(|nonce| nonce.as_str()) == Some(ANSWER_NONCE)
    }

    /// Only a reply (type 19) answers the referenced message; other
    /// references (e.g. a forward) do not.
    pub(super) fn replied_message_id(&self) -> Option<&str> {
        if self.kind != REPLY_MESSAGE_TYPE {
            return None;
        }
        self.message_reference.as_ref()?.message_id.as_deref()
    }
}

/// What Discord leaves out here is unknown, not absent.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct ReferencedMessage {
    pub(super) author: IncomingAuthor,
    #[serde(rename = "type", default)]
    kind: Option<u8>,
    #[serde(default)]
    mentions: Option<Vec<MentionedUser>>,
    #[serde(default)]
    mention_roles: Option<Vec<String>>,
    #[serde(default)]
    mention_everyone: Option<bool>,
    #[serde(default)]
    message_reference: Option<IncomingReference>,
}

/// What a message is about, as far as its references tell.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum About<'a> {
    ItsOwnText,
    Message(&'a str),
    Unknown,
}

impl ReferencedMessage {
    /// A message of which only the author is known.
    pub(super) fn by(author: IncomingAuthor) -> Self {
        Self {
            author,
            kind: None,
            mentions: None,
            mention_roles: None,
            mention_everyone: None,
            message_reference: None,
        }
    }

    pub(super) fn about(&self) -> About<'_> {
        match (self.kind, &self.message_reference) {
            (Some(0), None) => About::ItsOwnText,
            (Some(REPLY_MESSAGE_TYPE), Some(reference)) => reference
                .message_id
                .as_deref()
                .map_or(About::Unknown, About::Message),
            _ => About::Unknown,
        }
    }

    /// False only when it is known to mention nobody besides the bot and its
    /// author.
    pub(super) fn may_name_others_than(&self, bot_user_id: &str) -> bool {
        let names_nobody_else = self.mention_everyone == Some(false)
            && self.mention_roles.as_ref().is_some_and(Vec::is_empty)
            && self.mentions.as_ref().is_some_and(|mentions| {
                mentions
                    .iter()
                    .all(|user| user.id == bot_user_id || user.id == self.author.id)
            });
        !names_nobody_else
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct IncomingAuthor {
    pub(super) id: String,
    pub(super) username: String,
    #[serde(default)]
    pub(super) bot: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct MentionedUser {
    pub(super) id: String,
}

/// Published in the event as is. Discord leaves out `content_type` when it does
/// not know it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct IncomingAttachment {
    /// Chosen by whoever posted the file.
    pub(super) filename: String,
    pub(super) content_type: Option<String>,
    pub(super) size: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct IncomingReference {
    #[serde(default)]
    pub(super) message_id: Option<String>,
}

/// Where a message lives: a top-level channel or a thread under `parent_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Placement {
    TopLevel,
    Thread { parent_id: String },
}

pub(super) fn parent_id_of(placement: &Placement) -> Option<&str> {
    match placement {
        Placement::TopLevel => None,
        Placement::Thread { parent_id } => Some(parent_id.as_str()),
    }
}

pub(super) fn message_url(message: &IncomingMessage) -> String {
    url_in_channel(message, &message.channel_id, &message.id)
}

pub(super) fn url_in_channel(
    message: &IncomingMessage,
    channel_id: &str,
    message_id: &str,
) -> String {
    format!(
        "https://discord.com/channels/{}/{channel_id}/{message_id}",
        message.guild_id
    )
}

/// Classifies a channel. A thread without `parent_id` violates Discord's
/// channel contract, so it is an error rather than a guessed top level.
pub(super) fn placement_of(info: &ChannelInfo) -> Result<Placement, AppError> {
    if !info.is_thread() {
        return Ok(Placement::TopLevel);
    }
    match &info.parent_id {
        Some(parent_id) => Ok(Placement::Thread {
            parent_id: parent_id.clone(),
        }),
        None => Err(AppError::new(
            ErrorKind::Api,
            format!(
                "thread channel {} (type {}) has no parent_id",
                info.id, info.kind
            ),
        )),
    }
}
