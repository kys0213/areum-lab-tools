//! Reads what the gateway sends. twilight's message type leaves out `nonce`,
//! the mark on the bot's own answers, so it is read next to the event.

use std::future::poll_fn;
use std::pin::Pin;

use futures_core::Stream;
use serde::Deserialize;
use serde_json::Value;
use twilight_gateway::error::ReceiveMessageError;
use twilight_gateway::{Event, EventTypeFlags, Message, parse};
use twilight_model::gateway::payload::incoming::MessageCreate;

use crate::common::error::{AppError, ErrorKind};

/// `MESSAGE_CREATE` only ever arrives when the message intents are requested,
/// so listing it unconditionally is harmless.
const WANTED_EVENTS: EventTypeFlags = EventTypeFlags::INTERACTION_CREATE
    .union(EventTypeFlags::READY)
    .union(EventTypeFlags::MESSAGE_CREATE);

pub(super) struct ReceivedEvent {
    pub(super) event: Event,
    pub(super) nonce: Option<Value>,
}

/// `None` once the gateway is closed for good. Loses nothing when it is dropped
/// halfway: a message taken from the stream is read without waiting.
pub(super) async fn next_event(
    stream: &mut (impl Stream<Item = Result<Message, ReceiveMessageError>> + Unpin),
) -> Option<Result<ReceivedEvent, ReceiveMessageError>> {
    loop {
        let message = poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await?;
        if let Some(received) = message.and_then(read).transpose() {
            return Some(received);
        }
    }
}

/// `None` for an event nobody here wants.
fn read(message: Message) -> Result<Option<ReceivedEvent>, ReceiveMessageError> {
    match message {
        Message::Close(frame) => Ok(Some(ReceivedEvent {
            event: Event::GatewayClose(frame),
            nonce: None,
        })),
        Message::Text(json) => {
            let nonce = nonce_in(&json);
            let event = parse(json, WANTED_EVENTS)?;
            Ok(event.map(|event| ReceivedEvent {
                event: event.into(),
                nonce,
            }))
        }
    }
}

fn nonce_in(json: &str) -> Option<Value> {
    #[derive(Deserialize)]
    struct Envelope {
        d: Data,
    }
    #[derive(Deserialize)]
    struct Data {
        nonce: Option<Value>,
    }
    // Events that carry no object have no nonce either.
    serde_json::from_str::<Envelope>(json).ok()?.d.nonce
}

/// The message in Discord's own shape, as the trigger takes it.
pub(super) fn message_payload(
    message: &MessageCreate,
    nonce: Option<Value>,
) -> Result<Value, AppError> {
    let mut payload = serde_json::to_value(&message.0).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to serialize gateway message: {e}"),
        )
    })?;
    if let Some(nonce) = nonce {
        payload["nonce"] = nonce;
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::task::{Context, Poll};

    use serde_json::json;

    use super::super::incoming_message::IncomingMessage;
    use super::*;
    use crate::common::api::ANSWER_NONCE;

    struct Coming(VecDeque<Message>);

    impl Stream for Coming {
        type Item = Result<Message, ReceiveMessageError>;

        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(self.0.pop_front().map(Ok))
        }
    }

    fn coming(messages: impl IntoIterator<Item = Message>) -> Coming {
        Coming(messages.into_iter().collect())
    }

    fn message_create(nonce: Option<Value>) -> Message {
        let mut message = json!({
            "id": "10", "channel_id": "20", "guild_id": "40", "type": 0, "content": "hi",
            "author": {"id": "30", "username": "bot", "discriminator": "0", "avatar": null},
            "timestamp": "2024-01-01T00:00:00.000000+00:00", "edited_timestamp": null,
            "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
            "attachments": [], "embeds": [], "pinned": false
        });
        if let Some(nonce) = nonce {
            message["nonce"] = nonce;
        }
        let event = json!({"op": 0, "t": "MESSAGE_CREATE", "s": 1, "d": message});
        Message::Text(event.to_string())
    }

    async fn incoming(message: Message) -> IncomingMessage {
        let received = next_event(&mut coming([message])).await.unwrap().unwrap();
        let Event::MessageCreate(message) = received.event else {
            panic!("not a message: {:?}", received.event);
        };
        let payload = message_payload(&message, received.nonce).unwrap();
        serde_json::from_value(payload).unwrap()
    }

    #[tokio::test]
    async fn mark_on_an_own_answer_survives_the_gateway() {
        assert!(
            incoming(message_create(Some(json!(ANSWER_NONCE))))
                .await
                .is_marked_answer()
        );
        for other in [None, Some(json!(7)), Some(json!("other"))] {
            let message = incoming(message_create(other.clone())).await;
            assert_eq!(message.id, "10");
            assert!(!message.is_marked_answer(), "{other:?}");
        }
    }

    #[tokio::test]
    async fn unwanted_events_are_passed_over_and_the_close_is_kept() {
        let heartbeat_ack = Message::Text(r#"{"op":11,"d":null}"#.to_owned());
        let typing = Message::Text(r#"{"op":0,"t":"TYPING_START","s":1,"d":{}}"#.to_owned());
        let mut stream = coming([heartbeat_ack, typing, Message::Close(None)]);

        let received = next_event(&mut stream).await.unwrap().unwrap();

        assert!(matches!(received.event, Event::GatewayClose(None)));
        assert!(next_event(&mut stream).await.is_none());
    }
}
