//! `send` and `ask create` with `--orca-chat`: record which Orca chat a sent message belongs to, so
//! the daemon hands people's answers back to that chat.

use std::collections::HashSet;
use std::path::Path;

use crate::common::api::DiscordApi;
use crate::common::config::{Config, ListedChannels};
use crate::common::store::{AskStore, NewAsk};
use crate::common::time::{now_rfc3339, rfc3339_after_secs};
use crate::output::{AppError, ErrorKind, SendData};

/// How long people may be answering a question: the longest `--listen-for`.
/// While they may, an answer that names no question is not taken as settled.
const ASKED_SECS: u64 = MAX_LISTEN_SECS;
/// Long enough that an answer the next morning still arrives.
const DEFAULT_LISTEN_SECS: u64 = 24 * 60 * 60;
const MAX_LISTEN_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_CHAT_ID_CHARS: usize = 128;

/// A validated `--orca-chat` / `--listen-for` pair with its store already
/// open, so everything that can fail before the message goes out has.
pub(crate) struct ReplyLink {
    store: AskStore,
    chat_id: String,
    listen_secs: Option<u64>,
    is_listening_requested: bool,
    listed: ListedChannels,
    issue_channels: HashSet<String>,
    in_thread: bool,
    /// Whether the next message sent is the question, which is noted so that
    /// answers are matched to it. An issue channel notes none: a new post
    /// there is a new issue, never an answer.
    is_question: bool,
    /// Answers somebody and takes only replies itself.
    is_answer: bool,
}

impl ReplyLink {
    /// `config` needs `on_message_orca`. Without it, or without a daemon, no
    /// answer could ever arrive, so the send is refused rather than posting a
    /// question nobody listens to. `listen_secs`: `None` is the default, 0 is
    /// off.
    pub(crate) fn prepare(
        db_path: &Path,
        chat_id: &str,
        listen_secs: Option<u64>,
        config: &Config,
        is_daemon_running: impl FnOnce() -> Result<bool, AppError>,
    ) -> Result<Self, AppError> {
        validate_chat_id(chat_id)?;
        let is_listening_requested = listen_secs.is_some();
        let listen_secs = match listen_secs.unwrap_or(DEFAULT_LISTEN_SECS) {
            0 => None,
            secs if secs <= MAX_LISTEN_SECS => Some(secs),
            _ => {
                return Err(AppError::new(
                    ErrorKind::Usage,
                    format!(
                        "--listen-for must be at most {MAX_LISTEN_SECS} seconds (7 days), or 0 to \
                         take only replies and thread messages"
                    ),
                ));
            }
        };
        if config.on_message_orca.is_none() {
            return Err(AppError::new(
                ErrorKind::Config,
                "--orca-chat needs on_message_orca in config: without it no answer is forwarded",
            ));
        }
        if !is_daemon_running()? {
            return Err(AppError::new(
                ErrorKind::Usage,
                "daemon not running — run 'discord daemon start'",
            ));
        }
        Ok(Self {
            store: AskStore::open(db_path)?,
            chat_id: chat_id.to_owned(),
            listen_secs,
            is_listening_requested,
            listed: config.listed_channels(),
            issue_channels: config.issue_channel_ids(),
            in_thread: false,
            is_question: true,
            is_answer: false,
        })
    }

    /// The message is a Discord reply. One that asks something back says so by
    /// listening for answers.
    pub(crate) fn into_reply(mut self) -> Self {
        self.is_answer = self.listen_secs.is_none();
        self
    }

    /// Looks up where the message goes; call before sending. The daemon only
    /// hears the listed channels and their threads, so a question posted
    /// anywhere else could never be answered and is refused.
    pub(crate) async fn locate(
        &mut self,
        api: &impl DiscordApi,
        channel_id: &str,
    ) -> Result<(), AppError> {
        let info = api.get_channel(channel_id).await?;
        self.in_thread = info.is_thread();
        let thread_parent = info.parent_id.as_deref().filter(|_| self.in_thread);
        if self.listed.hears(channel_id, thread_parent) {
            if self.issue_channels.contains(channel_id) {
                self.is_question = false;
                if self.listen_secs.is_some() && self.is_listening_requested {
                    eprintln!(
                        "warning: --listen-for has no effect in an issue channel: a new post there \
                         is a new issue; replies and the thread of this message still arrive"
                    );
                }
            }
            return Ok(());
        }
        Err(AppError::new(
            ErrorKind::Config,
            format!(
                "--orca-chat needs a channel listed in config (or a thread under one): \
                 the daemon does not listen to {channel_id}"
            ),
        ))
    }

    /// Links one posted message; the first one is the question. The
    /// message is already out, so a failure names it: resending would
    /// duplicate the post.
    pub(crate) fn record(&mut self, sent: &SendData) -> Result<(), AppError> {
        let is_question = std::mem::take(&mut self.is_question);
        self.store_link(&sent.channel_id, &sent.message_id, is_question)
            .map_err(|mut err| {
                err.message = format!(
                    "message sent as [{}] but not linked to the Orca chat, do not resend: {}",
                    sent.message_id, err.message
                );
                err
            })
    }

    /// Records a posted button question together with its links, or nothing.
    pub(crate) fn record_ask(&self, ask: NewAsk) -> Result<(), AppError> {
        self.store.atomically(|store| {
            self.store_link(&ask.channel_id, &ask.ask_id, self.is_question)?;
            store.set_answer_chat(&ask.ask_id, &self.chat_id, &now_rfc3339())?;
            store.insert_ask(ask)
        })
    }

    fn store_link(
        &self,
        channel_id: &str,
        message_id: &str,
        is_question: bool,
    ) -> Result<(), AppError> {
        self.store
            .set_thread_chat(message_id, &self.chat_id, &now_rfc3339())?;
        // A thread that has a chat keeps it: a thread opened from a message has
        // that message's id, so moving the thread would move the answers to
        // the message too. Listening in it wins while it lasts.
        if self.in_thread {
            self.store
                .join_thread(channel_id, &self.chat_id, &now_rfc3339())?;
        }
        if !is_question {
            return Ok(());
        }
        if self.is_answer {
            self.store
                .note_answer(channel_id, message_id, &rfc3339_after_secs(ASKED_SECS))?;
        } else {
            self.store.note_question(
                channel_id,
                message_id,
                &rfc3339_after_secs(ASKED_SECS),
                self.listen_secs.map(rfc3339_after_secs).as_deref(),
            )?;
        }
        Ok(())
    }
}

/// The id becomes the value of the orca CLI's `--chat`, where `new` and a
/// leading dash mean something else.
fn validate_chat_id(chat_id: &str) -> Result<(), AppError> {
    let well_formed = !chat_id.is_empty()
        && chat_id.chars().count() <= MAX_CHAT_ID_CHARS
        && !chat_id.starts_with('-')
        && chat_id != "new"
        && chat_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if well_formed {
        return Ok(());
    }
    Err(AppError::new(
        ErrorKind::Usage,
        format!("--orca-chat must be an Orca chat id (see `orca bot chats`), got {chat_id:?}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::testutil::{MockDiscordApi, listening_config};
    use crate::common::api::ChannelInfo;

    struct TempDb(std::path::PathBuf);

    impl TempDb {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "areum-discord-reply-link-{}-{label}.db",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            Self(path)
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn prepare(db: &TempDb, chat: &str, listen: Option<u64>) -> Result<ReplyLink, AppError> {
        ReplyLink::prepare(&db.0, chat, listen, &listening_config(), || Ok(true))
    }

    fn sent(id: &str) -> SendData {
        SendData {
            message_id: id.to_owned(),
            channel_id: "c1".to_owned(),
            timestamp: "2026-12-28T00:00:00Z".to_owned(),
            attachments: vec![],
        }
    }

    #[test]
    fn recording_links_the_message_without_opening_the_channel() {
        let db = TempDb::new("link");
        prepare(&db, "chat-a", Some(0))
            .unwrap()
            .record(&sent("q1"))
            .unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(
            store.listened_question("c1", &now_rfc3339(), "z9").unwrap(),
            None
        );
    }

    fn in_thread(mut link: ReplyLink) -> ReplyLink {
        link.in_thread = true;
        link
    }

    #[test]
    fn question_in_a_thread_without_a_chat_brings_the_rest_of_it_to_its_chat() {
        for listen in [None, Some(0)] {
            let db = TempDb::new(&format!("thread-{listen:?}"));
            in_thread(prepare(&db, "chat-a", listen).unwrap())
                .record(&sent("q1"))
                .unwrap();

            let store = AskStore::open(&db.0).unwrap();
            for (id, is_joined) in [("c1", true), ("q1", false)] {
                assert_eq!(store.thread_chat(id).unwrap().as_deref(), Some("chat-a"));
                assert_eq!(store.is_joined_thread(id).unwrap(), is_joined, "{id}");
            }
        }
    }

    #[test]
    fn asking_in_the_thread_of_a_question_leaves_the_question_with_its_chat() {
        let db = TempDb::new("thread-owner");
        let store = AskStore::open(&db.0).unwrap();
        store
            .set_thread_chat("c1", "chat-a", &now_rfc3339())
            .unwrap();

        let mut link = prepare(&db, "chat-b", None).unwrap();
        link.in_thread = true;
        link.record(&sent("m1")).unwrap();

        assert_eq!(store.thread_chat("c1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(store.thread_chat("m1").unwrap().as_deref(), Some("chat-b"));
        assert_eq!(
            store
                .listened_question("c1", &now_rfc3339(), "z9")
                .unwrap()
                .as_deref(),
            Some("m1")
        );
    }

    #[test]
    fn plain_messages_are_taken_for_a_day_unless_told_otherwise() {
        let db = TempDb::new("default-listen");
        prepare(&db, "chat-a", None)
            .unwrap()
            .record(&sent("q1"))
            .unwrap();

        let question_after = |secs| {
            AskStore::open(&db.0)
                .unwrap()
                .listened_question("c1", &rfc3339_after_secs(secs), "z9")
                .unwrap()
        };
        assert_eq!(question_after(23 * 3600).as_deref(), Some("q1"));
        assert_eq!(question_after(25 * 3600), None);
    }

    #[test]
    fn listen_for_opens_the_channel_until_the_deadline() {
        let db = TempDb::new("listen");
        prepare(&db, "chat-a", Some(3600))
            .unwrap()
            .record(&sent("q1"))
            .unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(
            store
                .listened_question("c1", &now_rfc3339(), "z9")
                .unwrap()
                .as_deref(),
            Some("q1")
        );
        assert_eq!(
            store
                .listened_question("c1", &rfc3339_after_secs(3700), "z9")
                .unwrap(),
            None
        );
    }

    #[test]
    fn later_messages_are_linked_but_the_first_stays_the_question() {
        let db = TempDb::new("split");
        let mut link = prepare(&db, "chat-a", Some(3600)).unwrap();
        link.record(&sent("q1")).unwrap();
        link.record(&sent("q2")).unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(store.thread_chat("q2").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(
            store
                .listened_question("c1", &now_rfc3339(), "z9")
                .unwrap()
                .as_deref(),
            Some("q1")
        );
    }

    #[test]
    fn values_the_orca_cli_would_read_differently_are_rejected() {
        let db = TempDb::new("bad-chat");
        for bad in ["", "new", "--chat", "a b", "a\nb"] {
            let err = prepare(&db, bad, None).err().expect(bad);
            assert_eq!(err.kind, ErrorKind::Usage, "{bad:?}");
        }
    }

    #[test]
    fn listening_longer_than_the_limit_is_rejected() {
        let db = TempDb::new("bad-listen");
        let err = prepare(&db, "chat-a", Some(MAX_LISTEN_SECS + 1))
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::Usage);
    }

    #[tokio::test]
    async fn listening_in_an_issue_channel_is_dropped() {
        let db = TempDb::new("issue-channel");
        let mut config = listening_config();
        config.issue_channels = vec!["c1".to_owned()];
        let mut link = ReplyLink::prepare(&db.0, "chat-a", Some(60), &config, || Ok(true)).unwrap();
        let api = MockDiscordApi::new();
        api.channel_responses
            .borrow_mut()
            .push_back(Ok(ChannelInfo {
                id: "c1".to_owned(),
                kind: 0,
                parent_id: None,
            }));

        link.locate(&api, "c1").await.unwrap();
        link.record(&sent("q1")).unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(
            store.listened_question("c1", &now_rfc3339(), "z9").unwrap(),
            None
        );
    }

    #[test]
    fn asking_in_a_thread_without_listening_is_still_noted() {
        let db = TempDb::new("noted");
        let store = AskStore::open(&db.0).unwrap();
        store
            .set_thread_chat("c1", "chat-a", &now_rfc3339())
            .unwrap();
        in_thread(prepare(&db, "chat-b", Some(0)).unwrap())
            .record(&sent("b1"))
            .unwrap();

        let now = now_rfc3339();
        assert_eq!(store.listened_question("c1", &now, "z9").unwrap(), None);
        let noted = store.open_questions("c1", &now, "z9").unwrap();
        assert_eq!(noted.len(), 1);
        assert_eq!(noted[0].chat_id, "chat-b");
        assert!(!noted[0].takes_plain && !noted[0].is_answer);
    }

    #[test]
    fn reply_counts_as_a_question_only_when_it_listens() {
        let db = TempDb::new("reply");
        let store = AskStore::open(&db.0).unwrap();
        for (id, listen, is_answer) in [("r1", Some(0), true), ("r2", None, false)] {
            prepare(&db, "chat-a", listen)
                .unwrap()
                .into_reply()
                .record(&sent(id))
                .unwrap();
            let noted = store.open_questions("c1", &now_rfc3339(), "z9").unwrap();
            assert_eq!(noted[0].question_id, id);
            assert_eq!(noted[0].is_answer, is_answer, "{id}");
        }
    }

    #[tokio::test]
    async fn answers_are_heard_in_listed_channels_and_their_threads_only() {
        async fn locate(id: &str, kind: u8, parent: Option<&str>) -> Result<bool, AppError> {
            let db = TempDb::new(&format!("heard-{id}-{kind}"));
            let api = MockDiscordApi::new();
            api.channel_responses
                .borrow_mut()
                .push_back(Ok(ChannelInfo {
                    id: id.to_owned(),
                    kind,
                    parent_id: parent.map(str::to_owned),
                }));
            let mut link = prepare(&db, "chat-a", None).unwrap();
            link.locate(&api, id).await.map(|()| link.in_thread)
        }

        assert!(!locate("c1", 0, Some("category")).await.unwrap());
        assert!(locate("t1", 11, Some("c1")).await.unwrap());
        assert!(locate("c1", 11, Some("c8")).await.unwrap());
        for (id, kind, parent) in [
            ("c9", 0, None),
            ("c9", 11, Some("c8")),
            ("c9", 0, Some("c1")),
        ] {
            let err = locate(id, kind, parent).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Config, "{id} {kind} {parent:?}");
        }
    }

    #[test]
    fn a_question_nobody_can_answer_is_refused_before_sending() {
        let db = TempDb::new("deaf");
        let no_daemon =
            ReplyLink::prepare(&db.0, "chat-a", None, &listening_config(), || Ok(false));
        assert_eq!(no_daemon.err().unwrap().kind, ErrorKind::Usage);
        let no_forward = ReplyLink::prepare(&db.0, "chat-a", None, &Config::default(), || Ok(true));
        assert_eq!(no_forward.err().unwrap().kind, ErrorKind::Config);
    }
}
