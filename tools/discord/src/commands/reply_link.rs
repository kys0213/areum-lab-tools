//! `send --orca-chat`: records which Orca chat a sent message belongs to, so
//! the daemon hands people's answers back to that chat.

use std::collections::HashSet;
use std::path::Path;

use crate::common::api::DiscordApi;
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
}

impl ReplyLink {
    /// `forwards_to_orca` is whether config has `on_message_orca`. Without it,
    /// or without a daemon, no answer could ever arrive, so the send is
    /// refused rather than posting a question nobody listens to.
    pub(crate) fn prepare(
        db_path: &Path,
        chat_id: &str,
        listen_secs: Option<u64>,
        forwards_to_orca: bool,
        is_daemon_running: impl FnOnce() -> Result<bool, AppError>,
    ) -> Result<Self, AppError> {
        validate_chat_id(chat_id)?;
        if listen_secs.is_some_and(|secs| secs == 0 || secs > MAX_LISTEN_SECS) {
            return Err(AppError::new(
                ErrorKind::Usage,
                format!("--listen-for must be 1..={MAX_LISTEN_SECS} seconds (7 days)"),
            ));
        }
        if !forwards_to_orca {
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
        })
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
        if let Some(secs) = self.listen_secs.take() {
            self.store.listen_in_channel(
                &sent.channel_id,
                &sent.message_id,
                &rfc3339_after_secs(secs),
            )?;
        }
        Ok(())
    }
}

/// The daemon only hears `listed` channels and their threads, so a question
/// posted anywhere else could never be answered: refuse it before sending.
pub(crate) async fn ensure_answers_are_heard(
    api: &impl DiscordApi,
    channel_id: &str,
    listed: &HashSet<String>,
) -> Result<(), AppError> {
    if listed.contains(channel_id) {
        return Ok(());
    }
    let info = api.get_channel(channel_id).await?;
    if info.is_thread()
        && info
            .parent_id
            .is_some_and(|parent| listed.contains(&parent))
    {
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
    use crate::commands::testutil::MockDiscordApi;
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
        ReplyLink::prepare(&db.0, chat, listen, true, || Ok(true))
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
        let listed = HashSet::from(["c1".to_owned()]);
        let category = "c1";
        let place = |id: &str, kind, parent: Option<&str>| {
            let api = MockDiscordApi::new();
            api.channel_responses
                .borrow_mut()
                .push_back(Ok(ChannelInfo {
                    id: id.to_owned(),
                    kind,
                    parent_id: parent.map(str::to_owned),
                }));
            api
        };

        let listed_channel = MockDiscordApi::new();
        ensure_answers_are_heard(&listed_channel, "c1", &listed)
            .await
            .unwrap();
        assert!(listed_channel.channel_calls.borrow().is_empty());

        ensure_answers_are_heard(&place("t1", 11, Some("c1")), "t1", &listed)
            .await
            .unwrap();
        for api in [
            place("c9", 0, None),
            place("c9", 11, Some("c8")),
            place("c9", 0, Some(category)),
        ] {
            let err = ensure_answers_are_heard(&api, "c9", &listed)
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::Config);
        }
    }

    #[test]
    fn a_question_nobody_can_answer_is_refused_before_sending() {
        let db = TempDb::new("deaf");
        let no_daemon = ReplyLink::prepare(&db.0, "chat-a", None, true, || Ok(false));
        assert_eq!(no_daemon.err().unwrap().kind, ErrorKind::Usage);
        let no_forward = ReplyLink::prepare(&db.0, "chat-a", None, false, || Ok(true));
        assert_eq!(no_forward.err().unwrap().kind, ErrorKind::Config);
    }
}
