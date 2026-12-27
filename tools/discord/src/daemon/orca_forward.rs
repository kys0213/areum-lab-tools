//! Forwards a detected message to an Orca bot on this computer by running the
//! local `orca` CLI (`orchestration send --to bot:<name> --chat <id|new>`).
//! One conversation is one Orca chat: the first forward opens a new chat and
//! records its id under the conversation, later forwards continue the
//! recorded chat.

use std::collections::HashMap;
use std::path::Path;

use crate::common::config::OrcaForwardConfig;
use crate::common::error::{AppError, ErrorKind};
use crate::common::store::AskStore;
use crate::common::time::now_rfc3339;

use super::forwarded_message::{ForwardedMessage, OrcaChat, body};
use super::orca_cli::OrcaCli;

/// Validated `on_message_orca` settings plus a channel id -> alias map used
/// to make the chat title readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OrcaForward {
    cli: String,
    bot: String,
    alias_of: HashMap<String, String>,
}

impl OrcaForward {
    /// The CLI must be an absolute path: the daemon runs without a login
    /// shell's PATH, and the Orca CLI is usually not on PATH at all.
    pub(super) fn from_config(
        config: &OrcaForwardConfig,
        channels: &HashMap<String, String>,
    ) -> Result<Self, AppError> {
        if !Path::new(&config.cli).is_absolute() {
            return Err(AppError::new(
                ErrorKind::Config,
                format!(
                    "on_message_orca.cli must be an absolute path to the orca CLI, got {:?}",
                    config.cli
                ),
            ));
        }
        if config.bot.trim().is_empty() {
            return Err(AppError::new(
                ErrorKind::Config,
                "on_message_orca.bot must name the Orca bot that receives messages",
            ));
        }
        let alias_of = channels
            .iter()
            .map(|(alias, id)| (id.clone(), alias.clone()))
            .collect();
        Ok(Self {
            cli: config.cli.clone(),
            bot: config.bot.clone(),
            alias_of,
        })
    }

    /// Sends `message` to the chat recorded for its conversation, or to a new
    /// chat recorded afterwards. A recorded chat that no longer takes mail is
    /// logged and replaced by a new one, once, in every conversation it had. A timed-out send may still have
    /// arrived, so it fails without moving the conversation to another chat.
    pub(super) async fn forward(
        &self,
        cli: &impl OrcaCli,
        store: &AskStore,
        message: &ForwardedMessage<'_>,
    ) -> Result<(), AppError> {
        let key = message.conversation_key();
        let recorded = store.thread_chat(key)?;
        if let Some(chat) = &recorded {
            let (argv, body) = self.command(message, OrcaChat::Existing(chat));
            match cli.run(&argv, &body).await {
                Ok(_) => return link_answer(store, message, chat),
                Err(e) if e.kind == ErrorKind::Network => return Err(e),
                Err(e) => eprintln!(
                    "daemon: orca chat {chat} for thread {key} failed, \
                     starting a new chat: {}",
                    e.message
                ),
            }
        }
        let (argv, body) = self.command(message, OrcaChat::New);
        let stdout = cli.run(&argv, &body).await?;
        let chat = chat_id_from_output(&stdout)?;
        if let Some(gone) = &recorded {
            store.replace_chat(gone, &chat, &now_rfc3339())?;
        }
        store.set_thread_chat(key, &chat, &now_rfc3339())?;
        link_answer(store, message, &chat)
    }

    /// argv for the orca CLI and the body it reads from stdin
    /// (`--body-file -`). The bot sends as itself: outside an Orca terminal
    /// the CLI has no sender to infer and refuses a send without `--from`.
    /// `--json --full` makes the result carry the receiving chat.
    pub(super) fn command(
        &self,
        message: &ForwardedMessage<'_>,
        chat: OrcaChat<'_>,
    ) -> (Vec<String>, String) {
        let bot = format!("bot:{}", self.bot);
        let chat_arg = match chat {
            OrcaChat::New => "new",
            OrcaChat::Existing(id) => id,
        };
        let argv = [
            self.cli.as_str(),
            "orchestration",
            "send",
            "--from",
            &bot,
            "--to",
            &bot,
            "--chat",
            chat_arg,
            "--type",
            "handoff",
            "--subject",
            &self.subject(message),
            "--body-file",
            "-",
            "--json",
            "--full",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        (argv, body(message, chat, &self.cli, &bot))
    }

    fn subject(&self, message: &ForwardedMessage<'_>) -> String {
        let place = match message.parent_channel_id {
            Some(parent) => format!("{} 스레드", self.channel_label(parent)),
            None => self.channel_label(message.channel_id),
        };
        format!(
            "Discord {}: {} · {place}",
            message.trigger_label, message.author_username
        )
    }

    fn channel_label(&self, channel_id: &str) -> String {
        match self.alias_of.get(channel_id) {
            Some(alias) => format!("#{alias}"),
            None => format!("#{channel_id}"),
        }
    }
}

/// Records the chat under an answer's own id, so replies to it and a thread
/// opened from it stay in the chat. The surrounding thread or channel is not
/// linked. Nothing is recorded for an assumed answer: replies to unrelated
/// talk would keep reaching the chat after the channel closes.
fn link_answer(
    store: &AskStore,
    message: &ForwardedMessage<'_>,
    chat: &str,
) -> Result<(), AppError> {
    if message.is_assumed() || message.conversation_key() == message.message_id {
        return Ok(());
    }
    store.set_thread_chat(message.message_id, chat, &now_rfc3339())
}

/// Prefix of the receiving handle in a send result; the rest is the chat id
/// that `--chat` takes.
const CHAT_HANDLE_PREFIX: &str = "orca_session_id:";

/// Reads the receiving chat id from `orchestration send --json --full`
/// output (`result.message.to_handle`). Any other shape is a contract break
/// and fails, rather than recording a guessed id.
pub(super) fn chat_id_from_output(stdout: &str) -> Result<String, AppError> {
    let contract = |detail: &str| {
        AppError::new(
            ErrorKind::Api,
            format!(
                "orca send output has no chat id ({detail}): {}",
                stdout.trim()
            ),
        )
    };
    let value: serde_json::Value =
        serde_json::from_str(stdout).map_err(|e| contract(&format!("not JSON: {e}")))?;
    let handle = value
        .pointer("/result/message/to_handle")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| contract("no result.message.to_handle"))?;
    match handle.strip_prefix(CHAT_HANDLE_PREFIX) {
        Some(id) if !id.is_empty() => Ok(id.to_owned()),
        _ => Err(contract("to_handle is not a chat handle")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::author_role::AuthorRole;
    use crate::daemon::open_questions::NO_OPEN_QUESTIONS;

    const CLI: &str = "/Applications/Orca.app/Contents/Resources/bin/orca";

    fn forward(channels: &[(&str, &str)]) -> OrcaForward {
        let channels = channels
            .iter()
            .map(|(alias, id)| ((*alias).to_owned(), (*id).to_owned()))
            .collect();
        OrcaForward::from_config(
            &OrcaForwardConfig {
                cli: CLI.to_owned(),
                bot: "요라".to_owned(),
            },
            &channels,
        )
        .unwrap()
    }

    fn message<'a>(parent: Option<&'a str>) -> ForwardedMessage<'a> {
        ForwardedMessage {
            trigger_label: "멘션",
            author_username: "alice",
            author_role: AuthorRole::Other,
            channel_id: "333",
            parent_channel_id: parent,
            message_id: "444",
            message_url: "https://discord.com/channels/111/333/444",
            linked: None,
            has_text: true,
            attachments: &[],
            open_questions: &NO_OPEN_QUESTIONS,
            event_json: r#"{"channel_id":"333","message_id":"444"}"#,
        }
    }

    fn subject_of(argv: &[String]) -> &str {
        let at = argv.iter().position(|a| a == "--subject").unwrap();
        &argv[at + 1]
    }

    #[test]
    fn from_config_rejects_a_relative_cli_path() {
        let err = OrcaForward::from_config(
            &OrcaForwardConfig {
                cli: "orca".to_owned(),
                bot: "요라".to_owned(),
            },
            &HashMap::new(),
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn from_config_rejects_a_blank_bot_name() {
        let err = OrcaForward::from_config(
            &OrcaForwardConfig {
                cli: CLI.to_owned(),
                bot: " ".to_owned(),
            },
            &HashMap::new(),
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn command_sends_a_json_handoff_to_a_new_chat_of_the_bot_as_the_bot() {
        let (argv, _) = forward(&[]).command(&message(None), OrcaChat::New);
        let expected: Vec<String> = [
            CLI,
            "orchestration",
            "send",
            "--from",
            "bot:요라",
            "--to",
            "bot:요라",
            "--chat",
            "new",
            "--type",
            "handoff",
            "--subject",
            "Discord 멘션: alice · #333",
            "--body-file",
            "-",
            "--json",
            "--full",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(argv, expected);
    }

    #[test]
    fn command_continues_an_existing_chat_by_its_id() {
        let (argv, _) = forward(&[]).command(&message(Some("222")), OrcaChat::Existing("chat-1"));
        let at = argv.iter().position(|a| a == "--chat").unwrap();
        assert_eq!(argv[at + 1], "chat-1");
    }

    #[test]
    fn chat_id_is_read_from_the_receiving_handle() {
        let out = r#"{"ok":true,"result":{"message":{"id":"msg_1","to_handle":"orca_session_id:c5a8f59f-a8e6"}}}"#;
        assert_eq!(chat_id_from_output(out).unwrap(), "c5a8f59f-a8e6");
    }

    #[test]
    fn output_without_a_chat_handle_is_a_contract_error() {
        for out in [
            "not json",
            r#"{"ok":true,"result":{"messageId":"msg_1"}}"#,
            r#"{"ok":true,"result":{"message":{"to_handle":"bot:요라"}}}"#,
            r#"{"ok":true,"result":{"message":{"to_handle":"orca_session_id:"}}}"#,
        ] {
            let err = chat_id_from_output(out).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Api, "{out}");
        }
    }

    #[test]
    fn subject_uses_the_channel_alias_when_one_is_configured() {
        let (argv, _) = forward(&[("product-dev", "333")]).command(&message(None), OrcaChat::New);
        assert_eq!(subject_of(&argv), "Discord 멘션: alice · #product-dev");
    }

    #[test]
    fn subject_names_the_parent_channel_for_a_thread_message() {
        let (argv, _) =
            forward(&[("product-dev", "222")]).command(&message(Some("222")), OrcaChat::New);
        assert_eq!(
            subject_of(&argv),
            "Discord 멘션: alice · #product-dev 스레드"
        );
    }
}
