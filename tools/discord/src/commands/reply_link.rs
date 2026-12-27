//! `send --orca-chat`: records which Orca chat a sent message belongs to, so
//! the daemon hands people's answers back to that chat.

use std::collections::HashSet;
use std::path::Path;

use crate::common::api::DiscordApi;
use crate::common::config::Config;
use crate::common::store::AskStore;
use crate::common::time::{now_rfc3339, rfc3339_after_secs};
use crate::output::{AppError, ErrorKind, SendData};

const MAX_LISTEN_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_CHAT_ID_CHARS: usize = 128;

/// A validated `--orca-chat` / `--listen-for` pair with its store already
/// open, so everything that can fail before the message goes out has.
pub(crate) struct ReplyLink {
    store: AskStore,
    chat_id: String,
    listen_secs: Option<u64>,
    listed: HashSet<String>,
    in_thread: bool,
}

impl ReplyLink {
    /// `config` needs `on_message_orca`. Without it, or without a daemon, no
    /// answer could ever arrive, so the send is refused rather than posting a
    /// question nobody listens to.
    pub(crate) fn prepare(
        db_path: &Path,
        chat_id: &str,
        listen_secs: Option<u64>,
        config: &Config,
        is_daemon_running: impl FnOnce() -> Result<bool, AppError>,
    ) -> Result<Self, AppError> {
        validate_chat_id(chat_id)?;
        if listen_secs.is_some_and(|secs| secs == 0 || secs > MAX_LISTEN_SECS) {
            return Err(AppError::new(
                ErrorKind::Usage,
                format!("--listen-for must be 1..={MAX_LISTEN_SECS} seconds (7 days)"),
            ));
        }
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
            listed: config.listed_channels(),
            in_thread: false,
        })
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
        let listened = match self.in_thread {
            true => info.parent_id.as_deref(),
            false => Some(channel_id),
        };
        if listened.is_some_and(|id| self.listed.contains(id)) {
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

    /// Links one posted message; the first one also opens the channel. The
    /// message is already out, so a failure names it: resending would
    /// duplicate the post.
    pub(crate) fn record(&mut self, sent: &SendData) -> Result<(), AppError> {
        self.store_link(sent).map_err(|mut err| {
            err.message = format!(
                "message sent as [{}] but not linked to the Orca chat, do not resend: {}",
                sent.message_id, err.message
            );
            err
        })
    }

    fn store_link(&mut self, sent: &SendData) -> Result<(), AppError> {
        self.store
            .set_thread_chat(&sent.message_id, &self.chat_id, &now_rfc3339())?;
        let listen_secs = self.listen_secs.take();
        if self.in_thread {
            return self.link_thread(&sent.channel_id, listen_secs.is_some());
        }
        if let Some(secs) = listen_secs {
            self.store.listen_in_channel(
                &sent.channel_id,
                &sent.message_id,
                &rfc3339_after_secs(secs),
            )?;
        }
        Ok(())
    }

    /// Whatever people write next in the thread goes to this chat. A thread
    /// that already belongs to another chat is taken over only when the caller
    /// asked for plain messages too; its earlier messages stay linked where
    /// they were.
    fn link_thread(&self, thread_id: &str, wants_plain_messages: bool) -> Result<(), AppError> {
        if wants_plain_messages || self.store.thread_chat(thread_id)?.is_none() {
            self.store
                .set_thread_chat(thread_id, &self.chat_id, &now_rfc3339())?;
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
        prepare(&db, "chat-a", None)
            .unwrap()
            .record(&sent("q1"))
            .unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(store.listened_question("c1", &now_rfc3339()).unwrap(), None);
    }

    fn in_thread(mut link: ReplyLink) -> ReplyLink {
        link.in_thread = true;
        link
    }

    #[test]
    fn question_in_a_thread_brings_the_rest_of_the_thread_to_its_chat() {
        let db = TempDb::new("thread");
        in_thread(prepare(&db, "chat-a", None).unwrap())
            .record(&sent("q1"))
            .unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(store.thread_chat("c1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-a"));
    }

    #[test]
    fn thread_of_another_chat_is_taken_over_only_to_hear_plain_messages() {
        for (listen, owner) in [(None, "chat-a"), (Some(3600), "chat-b")] {
            let db = TempDb::new(&format!("thread-owner-{owner}"));
            let store = AskStore::open(&db.0).unwrap();
            store
                .set_thread_chat("c1", "chat-a", &now_rfc3339())
                .unwrap();

            in_thread(prepare(&db, "chat-b", listen).unwrap())
                .record(&sent("q1"))
                .unwrap();

            assert_eq!(store.thread_chat("c1").unwrap().as_deref(), Some(owner));
            assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-b"));
            assert_eq!(store.listened_question("c1", &now_rfc3339()).unwrap(), None);
        }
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
                .listened_question("c1", &now_rfc3339())
                .unwrap()
                .as_deref(),
            Some("q1")
        );
        assert_eq!(
            store
                .listened_question("c1", &rfc3339_after_secs(3700))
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
                .listened_question("c1", &now_rfc3339())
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
    fn listen_for_outside_the_range_is_rejected() {
        let db = TempDb::new("bad-listen");
        for bad in [0, MAX_LISTEN_SECS + 1] {
            let err = prepare(&db, "chat-a", Some(bad)).err().unwrap();
            assert_eq!(err.kind, ErrorKind::Usage);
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
        for (id, kind, parent) in [
            ("c9", 0, None),
            ("c9", 11, Some("c8")),
            ("c9", 0, Some("c1")),
            ("c1", 11, Some("c8")),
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
