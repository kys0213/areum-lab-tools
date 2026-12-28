//! The `send` command end to end: takes the caption from redirected stdin,
//! sends whole or split, and links what went out to the asking Orca chat.

use std::io::{IsTerminal, Read};

use crate::common::api::DiscordApi;
use crate::output::{AppError, Payload, SendData};

use super::reply_link::ReplyLink;
use super::send::{Destination, body_or_redirected_stdin, run_send, run_send_split};

/// The `send` flags that shape the message.
pub(crate) struct SendOptions {
    pub(crate) body: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) reply_to: Option<String>,
    pub(crate) files: Vec<String>,
    pub(crate) split: bool,
}

pub(crate) async fn run_send_command(
    api: &impl DiscordApi,
    channel_id: &str,
    options: &SendOptions,
    mut reply_link: Option<ReplyLink>,
    mut stdin: impl Read + IsTerminal,
) -> Result<Payload, AppError> {
    if options.reply_to.is_some() {
        reply_link = reply_link.map(ReplyLink::into_reply);
    }
    if let Some(link) = &mut reply_link {
        link.locate(api, channel_id).await?;
    }
    let to = Destination {
        channel_id,
        from_chat: reply_link.is_some(),
    };
    let text = options.text.as_deref();
    let body = body_or_redirected_stdin(
        options.body.as_deref(),
        text,
        !options.files.is_empty(),
        stdin.is_terminal(),
    );
    let reply_to = options.reply_to.as_deref();
    let read_stdin = || {
        let mut buffer = String::new();
        stdin.read_to_string(&mut buffer).map(|_| buffer)
    };
    let read_file = |path: &str| std::fs::read(path);
    let mut link_sent = |sent: &SendData| match &mut reply_link {
        Some(link) => link.record(sent),
        None => Ok(()),
    };
    if options.split {
        return run_send_split(
            api,
            to,
            body,
            text,
            reply_to,
            &options.files,
            read_stdin,
            read_file,
            link_sent,
        )
        .await;
    }
    let sent = run_send(
        api,
        to,
        body,
        text,
        reply_to,
        &options.files,
        read_stdin,
        read_file,
    )
    .await?;
    if let Payload::Send(data) = &sent {
        link_sent(data)?;
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::commands::testutil::{MockDiscordApi, listening_config};
    use crate::common::api::{ChannelInfo, SentMessage};
    use crate::common::store::AskStore;
    use crate::output::ErrorKind;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "areum-discord-send-command-{}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn options(body: Option<&str>, files: &[&Path], split: bool) -> SendOptions {
        SendOptions {
            body: body.map(str::to_owned),
            text: None,
            reply_to: None,
            files: files.iter().map(|p| p.display().to_string()).collect(),
            split,
        }
    }

    fn api() -> MockDiscordApi {
        let api = MockDiscordApi::new();
        api.send_responses.borrow_mut().push_back(Ok(SentMessage {
            id: "m1".to_owned(),
            channel_id: "chan1".to_owned(),
            timestamp: "2026-12-28T00:00:00Z".to_owned(),
            attachments: vec![],
        }));
        api
    }

    fn api_in(kind: u8) -> MockDiscordApi {
        let api = api();
        api.channel_responses
            .borrow_mut()
            .push_back(Ok(ChannelInfo {
                id: "chan1".to_owned(),
                kind,
                parent_id: Some("c1".to_owned()),
            }));
        api
    }

    fn sent_ids(payload: Payload) -> Vec<String> {
        match payload {
            Payload::Send(data) => vec![data.message_id],
            Payload::SendSplit(data) => data.messages.into_iter().map(|m| m.message_id).collect(),
            other => panic!("expected a send payload, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn redirected_stdin_is_the_caption_of_an_attachment() {
        let dir = TempDir::new("caption");
        let picture = dir.file("a.png", "png");
        let stdin = File::open(dir.file("stdin", "from stdin")).unwrap();
        let api = api();

        run_send_command(
            &api,
            "chan1",
            &options(None, &[&picture], false),
            None,
            stdin,
        )
        .await
        .unwrap();

        assert_eq!(api.send_calls.borrow()[0].content, "from stdin");
    }

    #[tokio::test]
    async fn everything_sent_is_linked_to_the_asking_chat() {
        for split in [false, true] {
            let dir = TempDir::new(&format!("link-{split}"));
            let db = dir.0.join("test.db");
            let link =
                ReplyLink::prepare(&db, "chat-a", None, &listening_config(), || Ok(true)).unwrap();
            let api = api_in(0);
            let stdin = File::open("/dev/null").unwrap();

            let sent = run_send_command(
                &api,
                "chan1",
                &options(Some("question"), &[], split),
                Some(link),
                stdin,
            )
            .await
            .unwrap();

            let store = AskStore::open(&db).unwrap();
            for id in sent_ids(sent) {
                assert_eq!(store.thread_chat(&id).unwrap().as_deref(), Some("chat-a"));
            }
            assert_eq!(store.thread_chat("chan1").unwrap(), None);
        }
    }

    #[tokio::test]
    async fn every_part_of_a_reply_or_a_post_of_a_chat_is_marked_as_an_answer() {
        for (reply_to, has_chat, is_answer) in [
            (None, false, false),
            (Some("7"), false, true),
            (None, true, true),
        ] {
            for (split, parts) in [(false, 1), (true, 2)] {
                let dir = TempDir::new(&format!("mark-{}-{has_chat}-{split}", reply_to.is_some()));
                let db = dir.0.join("test.db");
                let link = has_chat.then(|| {
                    ReplyLink::prepare(&db, "chat-a", None, &listening_config(), || Ok(true))
                        .unwrap()
                });
                let api = api_in(0);
                let second = api.send_responses.borrow()[0].clone();
                api.send_responses.borrow_mut().push_back(second);
                let body = if split {
                    "a".repeat(2001)
                } else {
                    "a".to_owned()
                };
                let options = SendOptions {
                    reply_to: reply_to.map(str::to_owned),
                    ..options(Some(&body), &[], split)
                };
                let stdin = File::open("/dev/null").unwrap();
                run_send_command(&api, "chan1", &options, link, stdin)
                    .await
                    .unwrap();

                let marks: Vec<bool> = api
                    .send_calls
                    .borrow()
                    .iter()
                    .map(|r| r.is_answer)
                    .collect();
                assert_eq!(marks, vec![is_answer; parts], "{reply_to:?} {has_chat}");
            }
        }
    }

    #[tokio::test]
    async fn question_nobody_would_hear_the_answer_to_is_not_sent() {
        let dir = TempDir::new("unheard");
        let db = dir.0.join("test.db");
        let link = ReplyLink::prepare(&db, "chat-a", None, &listening_config(), || Ok(true));
        let api = MockDiscordApi::new();
        api.channel_responses
            .borrow_mut()
            .push_back(Ok(ChannelInfo {
                id: "elsewhere".to_owned(),
                kind: 0,
                parent_id: None,
            }));

        let err = run_send_command(
            &api,
            "elsewhere",
            &options(Some("question"), &[], false),
            Some(link.unwrap()),
            File::open("/dev/null").unwrap(),
        )
        .await
        .unwrap_err();

        assert_eq!(err.kind, ErrorKind::Config);
        assert!(api.send_calls.borrow().is_empty());
    }

    #[tokio::test]
    async fn question_sent_into_a_thread_links_the_thread() {
        let dir = TempDir::new("thread");
        let db = dir.0.join("test.db");
        let link =
            ReplyLink::prepare(&db, "chat-a", None, &listening_config(), || Ok(true)).unwrap();

        run_send_command(
            &api_in(11),
            "chan1",
            &options(Some("question"), &[], false),
            Some(link),
            File::open("/dev/null").unwrap(),
        )
        .await
        .unwrap();

        let store = AskStore::open(&db).unwrap();
        assert_eq!(
            store.thread_chat("chan1").unwrap().as_deref(),
            Some("chat-a")
        );
    }

    #[tokio::test]
    async fn only_a_reply_that_does_not_listen_is_no_question() {
        for (reply_to, listen, is_answer) in [
            (Some("7"), Some(0), true),
            (Some("7"), None, false),
            (None, Some(0), false),
        ] {
            let dir = TempDir::new(&format!("reply-{}-{listen:?}", reply_to.is_some()));
            let db = dir.0.join("test.db");
            let link = ReplyLink::prepare(&db, "chat-a", listen, &listening_config(), || Ok(true))
                .unwrap();
            let options = SendOptions {
                reply_to: reply_to.map(str::to_owned),
                ..options(Some("text"), &[], false)
            };
            let stdin = File::open("/dev/null").unwrap();
            run_send_command(&api_in(0), "chan1", &options, Some(link), stdin)
                .await
                .unwrap();

            let store = AskStore::open(&db).unwrap();
            let now = crate::common::time::now_rfc3339();
            let noted = store.open_questions("chan1", &now, "99999").unwrap();
            assert_eq!(noted[0].is_answer, is_answer, "{reply_to:?} {listen:?}");
        }
    }
}
