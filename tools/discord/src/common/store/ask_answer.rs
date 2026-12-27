//! The adopted answer of an ask, and handing it over as a delivery when the
//! ask was sent for an Orca chat.

use crate::common::error::{AppError, ErrorKind};

use super::{AskRecord, AskStatus, AskStore, NewDelivery, PendingDelivery};

/// `kind` of a select-menu answer; its stored value is a JSON array of labels.
pub(crate) const KIND_MULTI_CHOICE: &str = "multi_choice";

/// Makes the `thread_chats` key of an ask's answers. The id alone is the key of
/// the thread people open from the question, which gets a chat for any ask.
const ANSWERS_KEY_PREFIX: &str = "ask:";

fn answers_key(ask_id: &str) -> String {
    format!("{ANSWERS_KEY_PREFIX}{ask_id}")
}

/// A press of a button or a submitted text that may become the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NewAnswer<'a> {
    pub(crate) ask_id: &'a str,
    pub(crate) channel_id: &'a str,
    /// A snowflake like any message id, so the answer takes its turn among the
    /// messages written before and after it.
    pub(crate) interaction_id: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) value: &'a str,
    pub(crate) answered_by: &'a str,
    pub(crate) answered_at: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Adoption {
    /// The ask was answered or timed out before.
    TooLate,
    Kept,
    /// Kept, and owed to the Orca chat that asked.
    OwedToChat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AskAnswer<'a> {
    pub(crate) kind: &'a str,
    /// A string, or an array of strings for a multi-choice answer.
    pub(crate) value: serde_json::Value,
    pub(crate) answered_by: &'a str,
    pub(crate) answered_at: &'a str,
}

impl AskRecord {
    /// `None` unless the ask is answered. `try_answer` is the only writer of
    /// that status and sets all four columns with it.
    pub(crate) fn answer(&self) -> Option<AskAnswer<'_>> {
        if self.status != AskStatus::Answered {
            return None;
        }
        let set = "try_answer sets every answer column alongside status = 'answered'";
        let kind = self.kind.as_deref().expect(set);
        let stored = self.value.as_deref().expect(set);
        let value = if kind == KIND_MULTI_CHOICE {
            serde_json::from_str(stored)
                .expect("daemon stores multi_choice values as a JSON array of labels")
        } else {
            serde_json::Value::String(stored.to_owned())
        };
        Some(AskAnswer {
            kind,
            value,
            answered_by: self.answered_by.as_deref().expect(set),
            answered_at: self.answered_at.as_deref().expect(set),
        })
    }
}

impl AskStore {
    /// From now on the answer of `ask_id` is owed to `chat_id`.
    pub(crate) fn set_answer_chat(
        &self,
        ask_id: &str,
        chat_id: &str,
        now: &str,
    ) -> Result<(), AppError> {
        self.set_thread_chat(&answers_key(ask_id), chat_id, now)
    }

    /// The chat that asked `ask`, unless another one has taken its place.
    pub(crate) fn asking_chat(&self, ask: &AskRecord) -> Result<Option<String>, AppError> {
        let key = answers_key(&ask.ask_id);
        if self.is_taken_over_since(&key, &ask.created_at)? {
            return Ok(None);
        }
        self.thread_chat(&key)
    }

    /// [`Self::try_answer`], together with the delivery when a chat waits for
    /// the answer: a crash in between would lose it.
    pub(crate) fn adopt_answer(&self, new: &NewAnswer<'_>) -> Result<Adoption, AppError> {
        let mut adoption = Adoption::TooLate;
        self.atomically(|store| {
            if !store.try_answer(
                new.ask_id,
                new.kind,
                new.value,
                new.answered_by,
                new.answered_at,
            )? {
                return Ok(());
            }
            let key = answers_key(new.ask_id);
            if store.thread_chat(&key)?.is_none() {
                adoption = Adoption::Kept;
                return Ok(());
            }
            let is_new = store.accept_delivery(
                &NewDelivery {
                    message_id: new.interaction_id.to_owned(),
                    channel_id: new.channel_id.to_owned(),
                    guild_id: String::new(),
                    conversation_key: key,
                    judgement: "{}".to_owned(),
                    takes_replies: false,
                },
                new.answered_at,
            )?;
            if !is_new {
                return Err(AppError::new(
                    ErrorKind::Internal,
                    format!("interaction {} was taken before", new.interaction_id),
                ));
            }
            adoption = Adoption::OwedToChat;
            Ok(())
        })?;
        Ok(adoption)
    }
}

impl PendingDelivery {
    /// The ask whose answer this delivers; `None` for a message.
    pub(crate) fn ask_id(&self) -> Option<&str> {
        self.conversation_key.strip_prefix(ANSWERS_KEY_PREFIX)
    }

    /// The Discord message that shows what became of the delivery.
    pub(crate) fn shown_on(&self) -> &str {
        self.ask_id().unwrap_or(&self.message_id)
    }
}
