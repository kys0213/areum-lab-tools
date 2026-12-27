//! Finds and reads what people wrote while the daemon was not connected. The
//! gateway replays only a short break; after a new session it says nothing
//! about what was missed.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::common::api::{ChannelActivity, DiscordApi};
use crate::common::config::ListedChannels;
use crate::common::error::AppError;
use crate::common::store::{AskStore, MissedPlace};
use crate::common::time::now_epoch_secs;

use super::discord_lookup::in_time;
use super::incoming_message::IncomingMessage;
use super::log::log;
use super::pause::Pause;

/// Older messages are not brought up any more.
const REACH: Duration = Duration::from_secs(24 * 60 * 60);

/// Discord does not promise that events arrive in the order of their ids. What
/// is read twice because of this is delivered once.
const OVERLAP: Duration = Duration::from_secs(60);

/// The most Discord returns at once.
const PAGE: u8 = 100;

/// Discord ids start with the milliseconds since then, followed by 22 other bits.
const DISCORD_EPOCH_SECS: u64 = 1_420_070_400;

/// Messages of one place, oldest first.
#[derive(Debug)]
pub(super) struct Page {
    pub(super) place: MissedPlace,
    pub(super) messages: Vec<IncomingMessage>,
    /// The newest one read, `None` when nothing is left behind it.
    next_after: Option<String>,
}

pub(super) struct CatchUp<'s> {
    store: &'s AskStore,
    /// Set from a new session until the places to read are written down.
    is_looking: bool,
    /// The newest message seen while looking. Written down only afterwards, or
    /// a crash in between would hide the gap.
    seen_meanwhile: Vec<String>,
    /// The smallest id a message of the session could have.
    session_start: String,
    has_forgotten: bool,
    pause: Pause,
}

impl<'s> CatchUp<'s> {
    pub(super) fn new(store: &'s AskStore) -> Self {
        Self {
            store,
            is_looking: false,
            seen_meanwhile: Vec::new(),
            session_start: id_at(now_epoch_secs()),
            has_forgotten: false,
            pause: Pause::default(),
        }
    }

    /// The very first session has missed nothing.
    pub(super) fn session_started(&mut self) -> Result<(), AppError> {
        if !self.is_looking {
            self.is_looking = true;
            self.session_start = id_at(now_epoch_secs());
        }
        if self.store.newest_seen()?.is_none() {
            self.start_from_here()?;
        }
        Ok(())
    }

    /// While nobody records what was handled, it must not look missed later.
    pub(super) fn forget(&mut self) -> Result<(), AppError> {
        if !self.has_forgotten {
            self.store.forget_seen()?;
            self.has_forgotten = true;
        }
        Ok(())
    }

    fn start_from_here(&mut self) -> Result<(), AppError> {
        self.store.set_newest_seen(&self.session_start)?;
        self.stop_looking()
    }

    fn stop_looking(&mut self) -> Result<(), AppError> {
        self.is_looking = false;
        for message_id in std::mem::take(&mut self.seen_meanwhile) {
            self.store.set_newest_seen(&message_id)?;
        }
        Ok(())
    }

    pub(super) fn saw(&mut self, message_id: &str) -> Result<(), AppError> {
        if self.is_looking {
            self.seen_meanwhile.push(message_id.to_owned());
            return Ok(());
        }
        self.store.set_newest_seen(message_id)
    }

    /// The next messages to handle, `None` when there are none or Discord does
    /// not answer now.
    pub(super) async fn next_page(
        &mut self,
        api: &impl DiscordApi,
        channels: &ListedChannels,
    ) -> Result<Option<Page>, AppError> {
        if self.pause.is_on() {
            return Ok(None);
        }
        if self.is_looking {
            self.look_for_gaps(api, channels)
                .await
                .inspect_err(|e| self.pause.after_failure_until(e.retry_after_ms))?;
        }
        while let Some(place) = self.store.next_missed_place()? {
            let after = later(&place.after_id, &oldest_in_reach());
            let what = format!("reading missed messages in {}", place.channel_id);
            match in_time(&what, api.messages_after(&place.channel_id, &after, PAGE)).await {
                Ok(messages) => {
                    self.pause.after_success();
                    return Ok(Some(page_of(place, messages)));
                }
                Err(e) if is_refused(&e) => {
                    log!("{}; skipped", e.message);
                    self.store.finish_missed_place(&place.channel_id)?;
                }
                Err(e) => {
                    self.pause.after_failure_until(e.retry_after_ms);
                    self.store.put_missed_place_last(&place.channel_id)?;
                    return Err(e);
                }
            }
        }
        Ok(None)
    }

    pub(super) fn finished(&self, page: &Page) -> Result<(), AppError> {
        let channel_id = &page.place.channel_id;
        match &page.next_after {
            Some(newest) => self.store.read_missed_up_to(channel_id, newest),
            None => self.store.finish_missed_place(channel_id),
        }
    }

    /// A message could not be taken; its page is read again later.
    pub(super) fn try_later(&mut self) {
        self.pause.after_failure();
    }

    /// Channels come before threads: a missed mention opens the conversation
    /// the messages of its thread belong to.
    async fn look_for_gaps(
        &mut self,
        api: &impl DiscordApi,
        channels: &ListedChannels,
    ) -> Result<(), AppError> {
        let (Some(seen), Some(first)) = (self.store.newest_seen()?, self.store.first_seen()?)
        else {
            return self.start_from_here();
        };
        let after = later(&before(&seen, OVERLAP), &first);
        let mut gaps = Vec::new();
        let mut threads = Vec::new();
        let mut guilds = BTreeSet::new();
        for channel_id in channels.ids() {
            let what = format!("looking for missed messages in {channel_id}");
            let channel = match in_time(&what, api.channel_activity(channel_id)).await {
                Ok(channel) => channel,
                Err(e) if is_refused(&e) => {
                    log!("{}; skipped", e.message);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let Some(guild_id) = channel.guild_id.clone() else {
                continue;
            };
            let what = format!("looking for archived threads in {channel_id}");
            match in_time(&what, api.archived_threads(channel_id)).await {
                Ok(archived) => threads.extend(archived.into_iter().map(|t| (guild_id.clone(), t))),
                // Only text and announcement channels have such a list. What
                // Discord answers for the others was not confirmed.
                Err(e) if is_refused(&e) => log!("{}; skipped", e.message),
                Err(e) => return Err(e),
            }
            guilds.insert(guild_id.clone());
            gaps.extend(gap_in(&channel, &guild_id, &after));
        }
        for guild_id in guilds {
            let what = "looking for active threads";
            match in_time(what, api.active_threads(&guild_id)).await {
                Ok(active) => threads.extend(active.into_iter().map(|t| (guild_id.clone(), t))),
                Err(e) if is_refused(&e) && e.http_status != Some(400) => {
                    log!("{}; skipped", e.message);
                }
                Err(e) => return Err(e),
            }
        }
        threads.retain(|(_, thread)| channels.hears(&thread.id, thread.parent_id.as_deref()));
        threads.sort_by_key(|(_, thread)| number(&thread.id));
        gaps.extend(
            threads
                .iter()
                .filter_map(|(guild_id, thread)| gap_in(thread, guild_id, &after)),
        );
        if !gaps.is_empty() {
            log!(
                "reading what was missed in {} channels and threads",
                gaps.len()
            );
        }
        self.store.add_missed_places(&gaps)?;
        self.stop_looking()
    }
}

fn gap_in(place: &ChannelActivity, guild_id: &str, after: &str) -> Option<MissedPlace> {
    let newest = place.last_message_id.as_deref()?;
    (number(newest) > number(after)).then(|| MissedPlace {
        channel_id: place.id.clone(),
        guild_id: guild_id.to_owned(),
        parent_id: place.parent_id.clone(),
        after_id: after.to_owned(),
    })
}

/// `messages` come newest first. One that cannot be read is left out, or it
/// would hold up everything behind it.
fn page_of(place: MissedPlace, messages: Vec<serde_json::Value>) -> Page {
    let is_full = messages.len() == usize::from(PAGE);
    let mut readable: Vec<IncomingMessage> = messages
        .into_iter()
        .filter_map(|mut json| {
            json["guild_id"] = place.guild_id.clone().into();
            serde_json::from_value(json)
                .inspect_err(|e| log!("a missed message in {} is malformed: {e}", place.channel_id))
                .ok()
        })
        .collect();
    readable.sort_by_key(|message| number(&message.id));
    Page {
        next_after: readable
            .last()
            .filter(|_| is_full)
            .map(|newest| newest.id.clone()),
        messages: readable,
        place,
    }
}

/// Discord does not take a request about this channel: a wrong id, no access,
/// or not there any more. It must not hold up the other channels. Any other
/// failure may pass, and what is skipped is never read again.
fn is_refused(error: &AppError) -> bool {
    matches!(error.http_status, Some(400 | 403 | 404))
}

fn oldest_in_reach() -> String {
    before(&id_at(now_epoch_secs()), REACH)
}

/// The smallest id Discord could give at that time.
pub(super) fn id_at(epoch_secs: u64) -> String {
    ((epoch_secs.saturating_sub(DISCORD_EPOCH_SECS) * 1000) << 22).to_string()
}

fn before(id: &str, by: Duration) -> String {
    let by = u64::try_from(by.as_millis()).expect("a day in milliseconds fits") << 22;
    number(id).saturating_sub(by).to_string()
}

fn later(a: &str, b: &str) -> String {
    if number(a) > number(b) { a } else { b }.to_owned()
}

/// Ids are decimal numbers; what is not sorts first.
fn number(id: &str) -> u64 {
    id.parse().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::error::ErrorKind;

    #[test]
    fn only_an_answer_that_will_not_change_skips_a_channel() {
        let cases = [
            (Some(403), true),
            (Some(404), true),
            (Some(400), true),
            (Some(401), false),
            (Some(408), false),
            (Some(429), false),
            (Some(500), false),
            (None, false),
        ];
        for (http_status, expected) in cases {
            let error = AppError {
                http_status,
                ..AppError::new(ErrorKind::Api, "x")
            };
            assert_eq!(is_refused(&error), expected, "{http_status:?}");
        }
    }
}
