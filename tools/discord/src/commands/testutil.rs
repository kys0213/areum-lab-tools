use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use crate::common::api::{
    Author, ChannelActivity, ChannelInfo, CreateThreadRequest, CreatedThread, DiscordApi, Message,
    SendRequest, SentMessage,
};
use crate::common::config::{Config, OrcaForwardConfig};
use crate::output::{AppError, ErrorKind};

use super::wait::Sleeper;

pub(crate) fn unreachable_read_file(_: &str) -> std::io::Result<Vec<u8>> {
    panic!("read_file should not be called")
}

pub(crate) fn unreachable_stdin() -> std::io::Result<String> {
    panic!("stdin should not be read")
}

pub(crate) type GetCall = (String, Option<String>, u8);

/// A recorded interaction-response / message-edit call: the ids involved plus
/// the JSON payload the daemon built, so tests assert the exact callback shape.
pub(crate) type InteractionCall = (String, String, serde_json::Value);

/// Scripted [`DiscordApi`]: each call pops the next queued response and
/// records the arguments it was invoked with.
pub(crate) struct MockDiscordApi {
    pub(crate) send_responses: RefCell<VecDeque<Result<SentMessage, AppError>>>,
    pub(crate) send_calls: RefCell<Vec<SendRequest>>,
    pub(crate) get_responses: RefCell<VecDeque<Result<Vec<Message>, AppError>>>,
    pub(crate) get_calls: RefCell<Vec<GetCall>>,
    pub(crate) thread_responses: RefCell<VecDeque<Result<CreatedThread, AppError>>>,
    pub(crate) thread_calls: RefCell<Vec<CreateThreadRequest>>,
    pub(crate) interaction_responses: RefCell<VecDeque<Result<(), AppError>>>,
    /// `(interaction_id, token, payload)` per `create_interaction_response`.
    pub(crate) interaction_calls: RefCell<Vec<InteractionCall>>,
    pub(crate) edit_components_responses: RefCell<VecDeque<Result<(), AppError>>>,
    /// `(channel_id, message_id, components)` per `edit_message_components`.
    pub(crate) edit_components_calls: RefCell<Vec<InteractionCall>>,
    pub(crate) channel_responses: RefCell<VecDeque<Result<ChannelInfo, AppError>>>,
    /// `channel_id` per `get_channel`.
    pub(crate) channel_calls: RefCell<Vec<String>>,
    /// When set, `get_channel` records the call and then never completes,
    /// standing in for a lookup that hangs (tests drive it with paused time).
    pub(crate) channel_hangs: Cell<bool>,
    /// Messages `get_message` finds; anything else is a 404.
    pub(crate) messages: RefCell<Vec<serde_json::Value>>,
    /// When set, every `get_message` fails with it.
    pub(crate) get_message_error: RefCell<Option<AppError>>,
    /// `(id, parent)` of the threads Discord lists.
    pub(crate) active: RefCell<Vec<(String, String)>>,
    pub(crate) archived: RefCell<Vec<(String, String)>>,
    /// What listing the archived threads of these channels fails with.
    pub(crate) unarchived: RefCell<HashMap<String, AppError>>,
    /// What reading these channels or messages, or listing the threads of these
    /// guilds, fails with.
    pub(crate) unreadable: RefCell<HashMap<String, AppError>>,
    /// `channel_id` per `channel_activity`.
    pub(crate) activity_calls: RefCell<Vec<String>>,
    /// `(channel_id, after)` per `messages_after`.
    pub(crate) after_calls: RefCell<Vec<(String, String)>>,
    /// `message_id` per `get_message`.
    pub(crate) message_calls: RefCell<Vec<String>>,
    pub(crate) reaction_responses: RefCell<VecDeque<Result<(), AppError>>>,
    /// One entry per `add_reaction` / `remove_reaction` call.
    pub(crate) reaction_calls: RefCell<Vec<ReactionCall>>,
    /// When set, reaction calls record themselves and then never complete,
    /// standing in for a Discord response that hangs.
    pub(crate) reaction_hangs: Cell<bool>,
}

/// A recorded reaction call: `remove` is false for `add_reaction`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReactionCall {
    pub(crate) remove: bool,
    pub(crate) channel_id: String,
    pub(crate) message_id: String,
    pub(crate) emoji: String,
}

impl MockDiscordApi {
    pub(crate) fn new() -> Self {
        Self {
            send_responses: RefCell::new(VecDeque::new()),
            send_calls: RefCell::new(Vec::new()),
            get_responses: RefCell::new(VecDeque::new()),
            get_calls: RefCell::new(Vec::new()),
            thread_responses: RefCell::new(VecDeque::new()),
            thread_calls: RefCell::new(Vec::new()),
            interaction_responses: RefCell::new(VecDeque::new()),
            interaction_calls: RefCell::new(Vec::new()),
            edit_components_responses: RefCell::new(VecDeque::new()),
            edit_components_calls: RefCell::new(Vec::new()),
            channel_responses: RefCell::new(VecDeque::new()),
            channel_calls: RefCell::new(Vec::new()),
            channel_hangs: Cell::new(false),
            messages: RefCell::new(Vec::new()),
            get_message_error: RefCell::new(None),
            active: RefCell::new(Vec::new()),
            archived: RefCell::new(Vec::new()),
            unarchived: RefCell::new(HashMap::new()),
            unreadable: RefCell::new(HashMap::new()),
            activity_calls: RefCell::new(Vec::new()),
            after_calls: RefCell::new(Vec::new()),
            message_calls: RefCell::new(Vec::new()),
            reaction_responses: RefCell::new(VecDeque::new()),
            reaction_calls: RefCell::new(Vec::new()),
            reaction_hangs: Cell::new(false),
        }
    }

    pub(crate) fn with_get_responses(responses: Vec<Result<Vec<Message>, AppError>>) -> Self {
        let api = Self::new();
        *api.get_responses.borrow_mut() = responses.into_iter().collect();
        api
    }

    pub(crate) fn with_thread_responses(responses: Vec<Result<CreatedThread, AppError>>) -> Self {
        let api = Self::new();
        *api.thread_responses.borrow_mut() = responses.into_iter().collect();
        api
    }
}

impl DiscordApi for MockDiscordApi {
    async fn send_message(&self, req: &SendRequest) -> Result<SentMessage, AppError> {
        self.send_calls.borrow_mut().push(req.clone());
        self.send_responses
            .borrow_mut()
            .pop_front()
            .expect("test must queue a send response before calling send_message")
    }

    async fn get_messages(
        &self,
        channel_id: &str,
        after: Option<&str>,
        limit: u8,
    ) -> Result<Vec<Message>, AppError> {
        self.get_calls
            .borrow_mut()
            .push((channel_id.to_owned(), after.map(str::to_owned), limit));
        self.get_responses
            .borrow_mut()
            .pop_front()
            .expect("test must queue a get_messages response before calling get_messages")
    }

    async fn create_thread(&self, req: &CreateThreadRequest) -> Result<CreatedThread, AppError> {
        self.thread_calls.borrow_mut().push(req.clone());
        self.thread_responses
            .borrow_mut()
            .pop_front()
            .expect("test must queue a thread response before calling create_thread")
    }

    async fn create_interaction_response(
        &self,
        interaction_id: &str,
        token: &str,
        payload: &serde_json::Value,
    ) -> Result<(), AppError> {
        self.interaction_calls.borrow_mut().push((
            interaction_id.to_owned(),
            token.to_owned(),
            payload.clone(),
        ));
        // Fire-and-forget callback: default to success so tests asserting only
        // the payload shape need not script an outcome for every call.
        self.interaction_responses
            .borrow_mut()
            .pop_front()
            .unwrap_or(Ok(()))
    }

    async fn edit_message_components(
        &self,
        channel_id: &str,
        message_id: &str,
        components: &serde_json::Value,
    ) -> Result<(), AppError> {
        self.edit_components_calls.borrow_mut().push((
            channel_id.to_owned(),
            message_id.to_owned(),
            components.clone(),
        ));
        self.edit_components_responses
            .borrow_mut()
            .pop_front()
            .unwrap_or(Ok(()))
    }

    async fn get_channel(&self, channel_id: &str) -> Result<ChannelInfo, AppError> {
        self.channel_calls.borrow_mut().push(channel_id.to_owned());
        if self.channel_hangs.get() {
            std::future::pending::<()>().await;
        }
        self.channel_responses
            .borrow_mut()
            .pop_front()
            .expect("test must queue a channel response before calling get_channel")
    }

    async fn get_message(
        &self,
        channel_id: &str,
        message_id: &str,
    ) -> Result<serde_json::Value, AppError> {
        self.message_calls.borrow_mut().push(message_id.to_owned());
        if let Some(error) = self.get_message_error.borrow().clone() {
            return Err(error);
        }
        if let Some(error) = self.unreadable.borrow().get(message_id) {
            return Err(error.clone());
        }
        self.messages
            .borrow()
            .iter()
            .find(|m| m["id"] == message_id && m["channel_id"] == channel_id)
            .cloned()
            .ok_or_else(|| AppError {
                http_status: Some(404),
                ..AppError::new(ErrorKind::Api, "Unknown Message")
            })
    }

    async fn messages_after(
        &self,
        channel_id: &str,
        after: &str,
        limit: u8,
    ) -> Result<Vec<serde_json::Value>, AppError> {
        self.after_calls
            .borrow_mut()
            .push((channel_id.to_owned(), after.to_owned()));
        if let Some(refused) = self.unreadable.borrow().get(channel_id) {
            return Err(refused.clone());
        }
        let number = |id: &serde_json::Value| id.as_str().unwrap().parse::<u64>().unwrap();
        let after: u64 = after.parse().unwrap();
        let mut found: Vec<_> = self
            .messages
            .borrow()
            .iter()
            .filter(|m| m["channel_id"] == channel_id && number(&m["id"]) > after)
            .cloned()
            .collect();
        found.sort_by_key(|m| number(&m["id"]));
        found.truncate(limit.into());
        found.reverse();
        Ok(found)
    }

    async fn channel_activity(&self, channel_id: &str) -> Result<ChannelActivity, AppError> {
        self.activity_calls.borrow_mut().push(channel_id.to_owned());
        if let Some(refused) = self.unreadable.borrow().get(channel_id) {
            return Err(refused.clone());
        }
        Ok(ChannelActivity {
            id: channel_id.to_owned(),
            guild_id: Some("g1".to_owned()),
            parent_id: None,
            last_message_id: self.newest_message_in(channel_id),
        })
    }

    async fn active_threads(&self, guild_id: &str) -> Result<Vec<ChannelActivity>, AppError> {
        if let Some(error) = self.unreadable.borrow().get(guild_id) {
            return Err(error.clone());
        }
        Ok(self.threads_in(&self.active))
    }

    async fn archived_threads(&self, channel_id: &str) -> Result<Vec<ChannelActivity>, AppError> {
        if let Some(error) = self.unarchived.borrow().get(channel_id) {
            return Err(error.clone());
        }
        let mut threads = self.threads_in(&self.archived);
        threads.retain(|thread| thread.parent_id.as_deref() == Some(channel_id));
        Ok(threads)
    }

    async fn add_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError> {
        self.record_reaction(false, channel_id, message_id, emoji)
            .await
    }

    async fn remove_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError> {
        self.record_reaction(true, channel_id, message_id, emoji)
            .await
    }
}

impl MockDiscordApi {
    fn newest_message_in(&self, channel_id: &str) -> Option<String> {
        self.messages
            .borrow()
            .iter()
            .filter(|m| m["channel_id"] == channel_id)
            .filter_map(|m| m["id"].as_str())
            .max_by_key(|id| id.parse::<u64>().unwrap())
            .map(str::to_owned)
    }

    fn threads_in(&self, threads: &RefCell<Vec<(String, String)>>) -> Vec<ChannelActivity> {
        threads
            .borrow()
            .iter()
            .map(|(id, parent)| ChannelActivity {
                id: id.clone(),
                guild_id: None,
                parent_id: Some(parent.clone()),
                last_message_id: self.newest_message_in(id),
            })
            .collect()
    }

    async fn record_reaction(
        &self,
        remove: bool,
        channel_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<(), AppError> {
        self.reaction_calls.borrow_mut().push(ReactionCall {
            remove,
            channel_id: channel_id.to_owned(),
            message_id: message_id.to_owned(),
            emoji: emoji.to_owned(),
        });
        if self.reaction_hangs.get() {
            std::future::pending::<()>().await;
        }
        // Default to success so trigger tests that do not care about the
        // reaction need not script one.
        self.reaction_responses
            .borrow_mut()
            .pop_front()
            .unwrap_or(Ok(()))
    }
}

/// Records sleep durations instead of actually waiting, so `wait` tests
/// run instantly and assert poll cadence deterministically.
pub(crate) struct FakeSleeper {
    pub(crate) calls: RefCell<Vec<Duration>>,
}

impl FakeSleeper {
    pub(crate) fn new() -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl Sleeper for FakeSleeper {
    async fn sleep(&self, dur: Duration) {
        self.calls.borrow_mut().push(dur);
    }
}

pub(crate) fn message(id: &str) -> Message {
    Message {
        id: id.to_owned(),
        channel_id: "c".into(),
        author: Author {
            id: "u1".into(),
            username: "alice".into(),
            bot: false,
        },
        content: "hi".into(),
        timestamp: "2024-01-01T00:00:00Z".into(),
        attachments: vec![],
        message_reference: None,
    }
}

/// Config with which the daemon forwards what it hears in `c1` and `chan1`.
pub(crate) fn listening_config() -> Config {
    Config {
        channels: ["c1", "chan1"]
            .map(|id| (id.to_owned(), id.to_owned()))
            .into(),
        on_message_orca: Some(OrcaForwardConfig {
            cli: "/bin/orca".to_owned(),
            bot: "bot".to_owned(),
        }),
        issue_channels: vec!["issue1".to_owned()],
        ..Config::default()
    }
}
