//! Thin twilight-gateway wiring: keeps a `Shard` connected, feeds each
//! `INTERACTION_CREATE` to the pure [`interactions`] logic and — when
//! `on_message`/`on_message_orca` is configured — each `MESSAGE_CREATE` to the
//! [`message_trigger`], plus runs the periodic expire/delivery/cleanup passes. twilight
//! owns Resume/reconnect/heartbeat and their backoff internally — our only
//! responsibility is to stop the daemon on a fatal close code (the shard's
//! stream ends only then) rather than looping into Discord's 1000-per-24h
//! Identify limit.
//!
//! This layer is deliberately kept minimal because it cannot be unit-tested
//! without a live gateway; the behaviour that carries logic lives in
//! [`interactions`] and [`message_trigger`] (pure, fully tested).
//! Real-connection coverage is the follow-up E2E step (spec §8).

use std::collections::VecDeque;
use std::path::Path;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use twilight_gateway::error::{ReceiveMessageError, ReceiveMessageErrorType};
use twilight_gateway::{Event, Intents, Shard, ShardId, ShardState};
use twilight_model::gateway::CloseCode;
use twilight_model::gateway::payload::incoming::{InteractionCreate, MessageCreate};

use crate::common::api::DiscordApi;
use crate::common::daemon_log;
use crate::common::error::{AppError, ErrorKind};
use crate::common::store::AskStore;
use crate::common::time::now_rfc3339;

use super::clicks_first::while_serving;
use super::dropped_message::log_unreadable;
use super::gateway_event::{ReceivedEvent, message_payload, next_event};
use super::hook_runner::{HookRunner, ProcessHookRunner};
use super::interactions::{ExpireRetryQueue, expire_and_disable, handle_interaction};
use super::log::log;
use super::message_trigger::MessageTrigger;
use super::orca_cli::{OrcaCli, ProcessOrcaCli};
use super::trigger_settings::MessageTriggerSettings;

/// How often to scan for asks whose `timeout_at` has passed. A few seconds is
/// timely enough for a human-in-the-loop deadline without busy-polling.
const EXPIRE_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// How often to look for messages Orca has not taken yet. Most looks find
/// nothing or a wait that has not passed.
const DELIVERY_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Retention cleanup cadence. `tokio::time::interval` fires once immediately, so
/// this also gives the startup cleanup the spec calls for.
const CLEANUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Days of resolved-ask history to keep (spec §3 retention default).
const RETENTION_DAYS: u32 = 30;

/// Runs the daemon event loop until SIGTERM (graceful `Ok`) or a fatal gateway
/// close (`Err`, no retry). Holds the `!Sync` [`AskStore`] across `.await`
/// points on a single task — never `tokio::spawn`ed — so the connection's
/// non-`Sync`-ness is not a problem.
pub(crate) async fn run(
    api: &impl DiscordApi,
    store: &AskStore,
    token: String,
    message_trigger: Option<MessageTriggerSettings>,
    log_path: Option<&Path>,
) -> Result<(), AppError> {
    let intents = gateway_intents(message_trigger.is_some());
    let mut events = GatewayEvents {
        shard: Shard::new(ShardId::ONE, token, intents),
        held: VecDeque::new(),
    };
    let mut message_trigger = message_trigger.map(|settings| {
        MessageTrigger::new(
            settings,
            ProcessHookRunner,
            ProcessOrcaCli::default(),
            store,
        )
    });
    // The code of the most recent gateway close frame; twilight emits it just
    // before ending the stream, so it explains a fatal close.
    let mut last_close_code: Option<u16> = None;
    let mut sigterm = signal(SignalKind::terminate()).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to install SIGTERM handler: {e}"),
        )
    })?;
    let mut expire_tick = tokio::time::interval(EXPIRE_POLL_INTERVAL);
    let mut delivery_tick = tokio::time::interval(DELIVERY_POLL_INTERVAL);
    // A pass can outlast the interval; catching up would only repeat it.
    delivery_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut cleanup_tick = tokio::time::interval(CLEANUP_INTERVAL);
    // Lives across ticks (not re-created per tick) so a transient edit
    // failure queued on one tick is retried on the next.
    let mut expire_retry_queue = ExpireRetryQueue::new();

    loop {
        tokio::select! {
            _ = sigterm.recv() => {
                // Graceful stop: the select! arms are cancel-safe, so an
                // in-flight callback is either already committed to the store
                // or simply retried by Discord — nothing to unwind here.
                return Ok(());
            }
            _ = expire_tick.tick() => {
                let work = upkeep(api, store, log_path, &mut expire_retry_queue);
                events.answer_clicks_during(work, api, store).await;
            }
            _ = delivery_tick.tick() => {
                if let Some(trigger) = message_trigger.as_mut() {
                    let work = async {
                        deliver(api, trigger).await;
                        if let Err(err) = trigger.retry_unjudged(api, &now_rfc3339()).await {
                            log!("judging pass failed: {}", err.to_human());
                        }
                        if let Err(err) = trigger.catch_up(api).await {
                            log!("catching up failed: {}", err.to_human());
                        }
                    };
                    events.answer_clicks_during(work, api, store).await;
                }
            }
            _ = cleanup_tick.tick() => {
                if let Err(err) = store.cleanup(RETENTION_DAYS, &now_rfc3339()) {
                    log!("retention cleanup failed: {}", err.to_human());
                }
            }
            item = events.next() => {
                let (item, nonce) = match item {
                    Some(Ok(received)) => (Some(Ok(received.event)), received.nonce),
                    Some(Err(err)) => (Some(Err(err)), None),
                    None => (None, None),
                };
                match item {
                    Some(Ok(Event::InteractionCreate(interaction))) => {
                        answer_click(api, store, &interaction).await;
                        if let Some(trigger) = message_trigger.as_mut() {
                            let work = deliver(api, trigger);
                            events.answer_clicks_during(work, api, store).await;
                        }
                    }
                    Some(Ok(Event::Ready(ready))) => {
                        let bot_user_id = ready.user.id.to_string();
                        if let Err(err) = on_ready(store, message_trigger.as_mut(), bot_user_id) {
                            log!("looking for missed messages failed: {}", err.to_human());
                        }
                    }
                    Some(Ok(Event::MessageCreate(message))) => {
                        if let Some(trigger) = message_trigger.as_mut() {
                            let work = on_message_create(api, trigger, &message, nonce);
                            events.answer_clicks_during(work, api, store).await;
                        }
                    }
                    Some(Ok(Event::GatewayClose(frame))) => {
                        last_close_code = frame.map(|f| f.code);
                    }
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        log_receive_error(store, &err);
                    }
                    None => return Err(fatal_close_error(events.shard.state(), last_close_code)),
                }
            }
        }
    }
}

type Received = Result<ReceivedEvent, ReceiveMessageError>;

struct GatewayEvents {
    shard: Shard,
    /// Came in while something else was going on.
    held: VecDeque<Received>,
}

impl GatewayEvents {
    /// `None` once the gateway is closed for good.
    async fn next(&mut self) -> Option<Received> {
        match self.held.pop_front() {
            Some(event) => Some(event),
            None => next_event(&mut self.shard).await,
        }
    }

    async fn answer_clicks_during<T>(
        &mut self,
        work: impl Future<Output = T>,
        api: &impl DiscordApi,
        store: &AskStore,
    ) -> T {
        let Self { shard, held } = self;
        while_serving(
            work,
            held,
            async || next_event(shard).await,
            async |received| match received {
                Ok(ReceivedEvent {
                    event: Event::InteractionCreate(interaction),
                    ..
                }) => {
                    answer_click(api, store, &interaction).await;
                    None
                }
                other => Some(other),
            },
        )
        .await
    }
}

/// One malformed or failed interaction must not take down the daemon: it is
/// logged, and the rest is served.
async fn answer_click(api: &impl DiscordApi, store: &AskStore, interaction: &InteractionCreate) {
    if let Err(err) = dispatch(api, store, interaction).await {
        log!("interaction handling failed: {}", err.to_human());
    }
}

async fn deliver<R: HookRunner, O: OrcaCli>(
    api: &impl DiscordApi,
    trigger: &mut MessageTrigger<'_, R, O>,
) {
    if let Err(err) = trigger.retry_undelivered(api, &now_rfc3339()).await {
        log!("delivery pass failed: {}", err.to_human());
    }
}

/// Ends the asks whose time is over and keeps the log file small.
async fn upkeep(
    api: &impl DiscordApi,
    store: &AskStore,
    log_path: Option<&Path>,
    expire_retry_queue: &mut ExpireRetryQueue,
) {
    if let Some(path) = log_path
        && let Err(err) = daemon_log::set_aside_if_large(path)
    {
        log!("setting the log aside failed: {}", err.to_human());
    }
    if let Err(err) = expire_and_disable(api, store, &now_rfc3339(), expire_retry_queue).await {
        log!("expire pass failed: {}", err.to_human());
    }
}

/// Serializes twilight's typed interaction back to the raw JSON shape the pure
/// logic consumes, then hands it off. The round-trip is faithful because
/// twilight's `Interaction` serializes with Discord's field names (`type`,
/// `data.custom_id`, `member.user.id`).
async fn dispatch(
    api: &impl DiscordApi,
    store: &AskStore,
    interaction: &InteractionCreate,
) -> Result<(), AppError> {
    let payload = serde_json::to_value(&interaction.0).map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to serialize gateway interaction: {e}"),
        )
    })?;
    handle_interaction(api, store, &payload, &now_rfc3339()).await
}

/// Message intents are requested only when message detection is configured
/// (`on_message` and/or `on_message_orca`).
/// `MESSAGE_CONTENT` is privileged: if it is not enabled in the Developer
/// Portal the gateway closes with 4014, so a daemon that does not use message
/// detection must not ask for it.
fn gateway_intents(message_detection: bool) -> Intents {
    if message_detection {
        Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT
    } else {
        Intents::empty()
    }
}

/// Without a trigger nobody follows the messages, so what comes in meanwhile
/// must not look missed later.
fn on_ready<R: HookRunner, O: OrcaCli>(
    store: &AskStore,
    trigger: Option<&mut MessageTrigger<'_, R, O>>,
    bot_user_id: String,
) -> Result<(), AppError> {
    match trigger {
        Some(trigger) => trigger.session_started(bot_user_id),
        None => store.forget_seen(),
    }
}

/// Runs one `MESSAGE_CREATE` through the trigger. Failures are logged and the
/// loop keeps serving — a bad message or hook must not stop the daemon.
async fn on_message_create<R: HookRunner, O: OrcaCli>(
    api: &impl DiscordApi,
    trigger: &mut MessageTrigger<'_, R, O>,
    message: &MessageCreate,
    nonce: Option<serde_json::Value>,
) {
    let result = match message_payload(message, nonce) {
        Ok(payload) => trigger.handle(api, &payload).await,
        Err(err) => Err(err),
    };
    match result {
        Ok(Some(kind)) => log!(
            "message {} in {} -> accepted ({kind:?})",
            message.id,
            message.channel_id
        ),
        Ok(None) => {}
        Err(err) => log!("message {} handling failed: {}", message.id, err.to_human()),
    }
}

/// twilight prints the whole event it could not read, message text included.
fn log_receive_error(store: &AskStore, err: &ReceiveMessageError) {
    let ReceiveMessageErrorType::Deserializing { event } = err.kind() else {
        log!("gateway receive error: {err}");
        return;
    };
    match unread_message(event) {
        Some(message) => log_unreadable(store, &message, None),
        None => log!("gateway receive error: an event could not be deserialized"),
    }
}

/// The message of a `MESSAGE_CREATE` event.
fn unread_message(event: &str) -> Option<serde_json::Value> {
    let mut event: serde_json::Value = serde_json::from_str(event).ok()?;
    (event["t"] == "MESSAGE_CREATE").then(|| event["d"].take())
}

/// Maps the terminal shard state to an error. twilight ends the stream only on
/// a non-reconnectable close code (4004 auth, 4013/4014 intents), so this is a
/// failure the daemon must not retry. An intents close names the Portal fix,
/// since only message detection requests a privileged intent.
fn fatal_close_error(state: ShardState, close_code: Option<u16>) -> AppError {
    let close = close_code.map(CloseCode::try_from);
    match (state, close) {
        (
            ShardState::FatallyClosed,
            Some(Ok(code @ (CloseCode::DisallowedIntents | CloseCode::InvalidIntents))),
        ) => AppError::new(
            ErrorKind::Config,
            format!(
                "gateway closed with {} ({code}): message detection (`on_message`/`on_message_orca` in config) \
                 needs the privileged Message Content intent. Enable \"Message Content Intent\" \
                 under Bot > Privileged Gateway Intents in the Discord Developer Portal, or remove \
                 `on_message`/`on_message_orca` from config; daemon will not retry",
                code as u16
            ),
        ),
        (ShardState::FatallyClosed, _) => AppError::new(
            ErrorKind::Auth,
            "gateway fatally closed (authentication failed or invalid intents); daemon will not retry",
        ),
        (other, _) => AppError::new(
            ErrorKind::Network,
            format!("gateway stream ended unexpectedly (state: {other:?})"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::MockDiscordApi;
    use crate::common::stderr::printed;

    #[tokio::test]
    async fn log_that_grows_too_large_is_set_aside_while_the_daemon_runs() {
        let name = format!("areum-discord-upkeep-{}.log", std::process::id());
        let path = std::env::temp_dir().join(name);
        let old = path.with_extension("log.old");
        let log = daemon_log::open(&path).unwrap();
        log.set_len(64 * 1024 * 1024).unwrap();

        let store = AskStore::open_in_memory().unwrap();
        let mut queue = ExpireRetryQueue::new();
        upkeep(&MockDiscordApi::new(), &store, Some(&path), &mut queue).await;

        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert!(old.exists());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&old).unwrap();
    }

    #[test]
    fn session_that_follows_no_messages_forgets_how_far_they_were_seen() {
        let store = AskStore::open_in_memory().unwrap();
        store.set_newest_seen("100").unwrap();
        let nobody: Option<&mut MessageTrigger<'_, ProcessHookRunner, ProcessOrcaCli>> = None;

        on_ready(&store, nobody, "999".to_owned()).unwrap();

        assert_eq!(store.newest_seen().unwrap(), None);
    }

    #[test]
    fn fatal_close_maps_to_non_retryable_auth_error() {
        let err = fatal_close_error(ShardState::FatallyClosed, Some(4004));
        assert_eq!(err.kind, ErrorKind::Auth);
        assert!(err.message.contains("will not retry"));
    }

    #[test]
    fn disallowed_intents_close_names_the_portal_fix() {
        let err = fatal_close_error(ShardState::FatallyClosed, Some(4014));
        assert_eq!(err.kind, ErrorKind::Config);
        assert!(err.message.contains("4014"));
        assert!(err.message.contains("Message Content Intent"));
        assert!(err.message.contains("Developer Portal"));
        assert!(err.message.contains("will not retry"));
    }

    #[test]
    fn invalid_intents_close_also_names_the_portal_fix() {
        let err = fatal_close_error(ShardState::FatallyClosed, Some(4013));
        assert_eq!(err.kind, ErrorKind::Config);
        assert!(err.message.contains("Message Content Intent"));
    }

    #[test]
    fn unexpected_stream_end_maps_to_network_error() {
        let err = fatal_close_error(ShardState::Active, None);
        assert_eq!(err.kind, ErrorKind::Network);
    }

    #[test]
    fn no_message_intents_without_on_message() {
        assert_eq!(gateway_intents(false), Intents::empty());
    }

    #[test]
    fn message_intents_requested_with_on_message() {
        assert_eq!(
            gateway_intents(true),
            Intents::GUILD_MESSAGES | Intents::MESSAGE_CONTENT
        );
    }

    #[test]
    fn unreadable_event_is_named_but_not_quoted() {
        let store = AskStore::open_in_memory().unwrap();
        for (event, logged) in [
            (
                r#"{"op":0,"t":"MESSAGE_CREATE","s":1,"d":{"id":"5","channel_id":"7","content":"private words"}}"#,
                "message 5 in 7 -> dropped (could not be read)",
            ),
            (
                r#"{"op":0,"t":"MESSAGE_CREATE","s":1,"d":{"content":"private words"}}"#,
                "message <unknown id> in <unknown id> -> dropped (could not be read)",
            ),
            (
                r#"{"op":0,"t":"INTERACTION_CREATE","s":1,"d":{"id":"5","token":"private words"}}"#,
                "gateway receive error: an event could not be deserialized",
            ),
        ] {
            let all = twilight_gateway::EventTypeFlags::all();
            let err = twilight_gateway::parse(event.to_owned(), all).unwrap_err();
            assert!(err.to_string().contains("private words"), "{err}");
            let lines = printed(|| log_receive_error(&store, &err));
            assert_eq!(lines.len(), 1);
            assert!(
                lines[0].ends_with(&format!(" daemon: {logged}")),
                "{lines:?}"
            );
        }
    }
}
