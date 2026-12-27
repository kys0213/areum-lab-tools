//! `send --orca-chat`: records which Orca chat a sent message belongs to, so
//! the daemon hands people's answers back to that chat.

use std::path::Path;

use crate::common::store::AskStore;
use crate::common::time::{now_rfc3339, rfc3339_after_secs};
use crate::output::{AppError, ErrorKind, Payload, SendData};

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

    /// Links every message `sent` reports. The messages are already posted,
    /// so a failure names them: resending would duplicate the post.
    pub(crate) fn record(&self, sent: &Payload) -> Result<(), AppError> {
        let messages: &[SendData] = match sent {
            Payload::Send(data) => std::slice::from_ref(data),
            Payload::SendSplit(data) => &data.messages,
            other => {
                return Err(AppError::new(
                    ErrorKind::Internal,
                    format!("only sent messages can be linked, got {other:?}"),
                ));
            }
        };
        self.record_messages(messages).map_err(|mut err| {
            let ids: Vec<&str> = messages.iter().map(|m| m.message_id.as_str()).collect();
            err.message = format!(
                "message sent as [{}] but not linked to the Orca chat, do not resend: {}",
                ids.join(", "),
                err.message
            );
            err
        })
    }

    fn record_messages(&self, messages: &[SendData]) -> Result<(), AppError> {
        for message in messages {
            self.store
                .set_thread_chat(&message.message_id, &self.chat_id, &now_rfc3339())?;
        }
        if let (Some(secs), Some(question)) = (self.listen_secs, messages.first()) {
            self.store.listen_in_channel(
                &question.channel_id,
                &question.message_id,
                &rfc3339_after_secs(secs),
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
    use crate::output::SendSplitData;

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
            .record(&Payload::Send(sent("q1")))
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
            .record(&Payload::Send(sent("q1")))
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
    fn every_chunk_of_a_split_send_is_linked() {
        let db = TempDb::new("split");
        prepare(&db, "chat-a", None)
            .unwrap()
            .record(&Payload::SendSplit(SendSplitData {
                messages: vec![sent("q1"), sent("q2")],
            }))
            .unwrap();

        let store = AskStore::open(&db.0).unwrap();
        assert_eq!(store.thread_chat("q1").unwrap().as_deref(), Some("chat-a"));
        assert_eq!(store.thread_chat("q2").unwrap().as_deref(), Some("chat-a"));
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

    #[test]
    fn a_question_nobody_can_answer_is_refused_before_sending() {
        let db = TempDb::new("deaf");
        let no_daemon = ReplyLink::prepare(&db.0, "chat-a", None, true, || Ok(false));
        assert_eq!(no_daemon.err().unwrap().kind, ErrorKind::Usage);
        let no_forward = ReplyLink::prepare(&db.0, "chat-a", None, false, || Ok(true));
        assert_eq!(no_forward.err().unwrap().kind, ErrorKind::Config);
    }
}
