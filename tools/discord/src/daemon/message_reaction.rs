//! The bot's own reactions that tell an author what became of their message.
//! They are a courtesy: a failure or timeout is one log line and no retry.

use std::time::Duration;

use crate::common::api::DiscordApi;

use super::log::log;

/// Upper bound for one reaction call, which runs on the gateway event loop.
pub(super) const REACTION_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Add,
    Remove,
}

pub(super) async fn react(
    api: &impl DiscordApi,
    change: Change,
    channel_id: &str,
    message_id: &str,
    emoji: &str,
) {
    let call = async {
        match change {
            Change::Add => api.add_reaction(channel_id, message_id, emoji).await,
            Change::Remove => api.remove_reaction(channel_id, message_id, emoji).await,
        }
    };
    let reason = match tokio::time::timeout(REACTION_TIMEOUT, call).await {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e.to_human(),
        Err(_) => format!("timed out after {REACTION_TIMEOUT:?}"),
    };
    log!("reaction {emoji} on message {message_id} failed: {reason}");
}
