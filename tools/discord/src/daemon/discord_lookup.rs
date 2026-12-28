//! What the daemon asks Discord about a message it was not told everything
//! about. Both calls run on the gateway event loop, so a slow response must
//! not stall every other event.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use crate::common::api::DiscordApi;
use crate::common::error::{AppError, ErrorKind};

use super::incoming_message::{IncomingMessage, Placement, placement_of};

pub(super) const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// Where channels live. A channel's thread-ness and parent never change, so
/// what was found is kept for the daemon's lifetime.
#[derive(Debug, Default)]
pub(super) struct ChannelPlacements {
    known: HashMap<String, Placement>,
}

impl ChannelPlacements {
    pub(super) fn known(&self, channel_id: &str) -> Option<Placement> {
        self.known.get(channel_id).cloned()
    }

    pub(super) async fn look_up(
        &mut self,
        api: &impl DiscordApi,
        channel_id: &str,
    ) -> Result<Placement, AppError> {
        let what = format!("channel lookup for {channel_id}");
        let info = in_time(&what, api.get_channel(channel_id)).await?;
        let placement = placement_of(&info)?;
        self.known.insert(channel_id.to_owned(), placement.clone());
        Ok(placement)
    }
}

/// Discord's REST message object is the gateway's without `guild_id`.
pub(super) async fn read_message(
    api: &impl DiscordApi,
    guild_id: &str,
    channel_id: &str,
    message_id: &str,
) -> Result<IncomingMessage, AppError> {
    let what = format!("reading message {message_id} again");
    let mut json = in_time(&what, api.get_message(channel_id, message_id)).await?;
    json["guild_id"] = guild_id.into();
    serde_json::from_value(json)
        .map_err(|_| AppError::new(ErrorKind::Api, format!("{what} failed: not a message")))
}

pub(super) async fn in_time<T>(
    what: &str,
    call: impl Future<Output = Result<T, AppError>>,
) -> Result<T, AppError> {
    match tokio::time::timeout(LOOKUP_TIMEOUT, call).await {
        Ok(result) => result.map_err(|e| AppError {
            message: format!("{what} failed: {}", e.message),
            ..e
        }),
        Err(_) => Err(AppError::new(
            ErrorKind::Network,
            format!("{what} timed out after {LOOKUP_TIMEOUT:?}"),
        )),
    }
}
