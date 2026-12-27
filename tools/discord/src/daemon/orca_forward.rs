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

use super::forwarded_message::{ForwardedMessage, OrcaChat, body};
use super::log::log;
use super::orca_cli::{OrcaCli, OrcaError};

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
    /// chat the caller records. A chat that is gone is replaced by a new one
    /// in every conversation it had. One that keeps refusing may work again, so
    /// it keeps its conversations; only this message goes to a new chat, on
    /// the last try. Every call names the same request id for the same message and
    /// chat, so Orca answers a repeated one from its record instead of
    /// delivering twice.
    pub(super) async fn forward(
        &self,
        cli: &impl OrcaCli,
        message: &ForwardedMessage<'_>,
        is_last_try: bool,
    ) -> Result<Arrival, ForwardError> {
        let key = message.conversation_key();
        let recorded = message.chat;
        let mut is_chat_gone = false;
        if let Some(chat) = recorded {
            let (argv, body) = self.command(message, OrcaChat::Existing(chat));
            match cli.run(&argv, &body).await {
                Ok(_) => return Ok(Arrival::in_chat(message, chat)),
                Err(OrcaError::Unreachable(reason)) => {
                    return Err(ForwardError::Unreachable(reason));
                }
                Err(OrcaError::Refused { code, message: why }) => match code.as_str() {
                    "request_mismatch" => {
                        self.earlier_send(cli, message, chat).await?;
                        return Ok(Arrival::in_chat(message, chat));
                    }
                    code if UNKNOWN_RESULT_CODES.contains(&code) => {
                        return Err(ForwardError::Final(why));
                    }
                    "bot_chat_not_found" => {
                        is_chat_gone = true;
                        log_new_chat(chat, key, &why);
                    }
                    _ if is_last_try => log_new_chat(chat, key, &why),
                    _ => return Err(ForwardError::Refused(why)),
                },
            }
        }
        let (argv, body) = self.command(message, OrcaChat::New);
        let chat = match cli.run(&argv, &body).await {
            Ok(stdout) => {
                chat_id_from_output(&stdout).map_err(|e| ForwardError::Final(e.message))?
            }
            Err(OrcaError::Unreachable(why)) => return Err(ForwardError::Unreachable(why)),
            Err(OrcaError::Refused { code, message: why }) => match code.as_str() {
                "request_mismatch" => self
                    .earlier_send(cli, message, "new")
                    .await?
                    .chat
                    .ok_or_else(|| {
                        ForwardError::Final("arrived, but its new chat is unknown".to_owned())
                    })?,
                code if UNKNOWN_RESULT_CODES.contains(&code) => {
                    return Err(ForwardError::Final(why));
                }
                _ => return Err(ForwardError::Refused(why)),
            },
        };
        let mut arrival = Arrival::in_chat(message, &chat);
        match recorded {
            Some(gone) if is_chat_gone => arrival.replaces = Some(gone.to_owned()),
            Some(_) => {}
            None => arrival.links.insert(0, key.to_owned()),
        }
        Ok(arrival)
    }

    /// The send that already used the request id of `message` and `chat`, with
    /// another text: the body changes when the message is edited or late. Fails
    /// unless Orca recorded that it landed.
    async fn earlier_send(
        &self,
        cli: &impl OrcaCli,
        message: &ForwardedMessage<'_>,
        chat: &str,
    ) -> Result<EarlierSend, ForwardError> {
        let request = request_id(message.message_id, chat);
        let argv = [
            self.cli.as_str(),
            "orchestration",
            "request-show",
            "--request",
            &request,
            "--json",
            "--full",
        ]
        .map(str::to_owned);
        let stdout = cli.run(&argv, "").await.map_err(|e| match e {
            OrcaError::Unreachable(why) => ForwardError::Unreachable(why),
            OrcaError::Refused { message, .. } => ForwardError::Final(message),
        })?;
        let shown: serde_json::Value = serde_json::from_str(&stdout)
            .map_err(|e| ForwardError::Final(format!("orca request-show is not JSON: {e}")))?;
        let state = shown
            .pointer("/result/state")
            .and_then(serde_json::Value::as_str);
        match state {
            Some("completed") => Ok(EarlierSend {
                chat: receiving_chat(&shown),
            }),
            Some("pending") => Err(ForwardError::Refused(
                "an earlier send of it has not finished".to_owned(),
            )),
            _ => Err(ForwardError::Final(
                "orca cannot tell whether an earlier send of it arrived".to_owned(),
            )),
        }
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
            "--retry-request",
            &request_id(message.message_id, chat_arg),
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

/// Why a message did not reach a chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ForwardError {
    /// Orca takes nothing now.
    Unreachable(String),
    /// Orca refused this message; another try may work.
    Refused(String),
    /// Another try cannot tell more, or could deliver twice.
    Final(String),
}

struct EarlierSend {
    /// Known when Orca shows the outcome it recorded.
    chat: Option<String>,
}

/// Orca knows the request but cannot say how it ended.
const UNKNOWN_RESULT_CODES: [&str; 2] = ["operation_unknown", "retry_not_replayable"];

fn log_new_chat(chat: &str, key: &str, why: &str) {
    log!("orca chat {chat} for thread {key} failed, starting a new chat: {why}");
}

/// The id Orca remembers a send by, in the UUID form `--retry-request` takes.
/// Derived, so that it is the same after a daemon restart.
fn request_id(message_id: &str, chat: &str) -> String {
    const FNV_OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const FNV_PRIME: u128 = 0x0000000001000000000000000000013b;
    let hash = format!("discord/{message_id}/{chat}")
        .bytes()
        .fold(FNV_OFFSET, |hash, byte| {
            (hash ^ u128::from(byte)).wrapping_mul(FNV_PRIME)
        });
    let hex = format!("{hash:032x}");
    format!(
        "{}-{}-8{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..]
    )
}

/// Where a message arrived. Recorded together with the end of its delivery: a
/// crash in between would send it again, to the chat it had just opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Arrival {
    chat: String,
    /// The chat that is gone.
    replaces: Option<String>,
    /// The messages and threads whose conversation is now in `chat`.
    links: Vec<String>,
}

impl Arrival {
    /// Links the answer's own id, so replies to it and a thread opened from it
    /// stay in the chat. The surrounding thread or channel is not linked, nor
    /// is an assumed answer: replies to unrelated talk would keep reaching the
    /// chat after the channel closes.
    fn in_chat(message: &ForwardedMessage<'_>, chat: &str) -> Self {
        let is_linked_already = message.conversation_key() == message.message_id;
        let links = match message.is_unaddressed() || is_linked_already {
            true => Vec::new(),
            false => vec![message.message_id.to_owned()],
        };
        Self {
            chat: chat.to_owned(),
            replaces: None,
            links,
        }
    }

    pub(super) fn record(&self, store: &AskStore, now: &str) -> Result<(), AppError> {
        if let Some(gone) = &self.replaces {
            store.replace_chat(gone, &self.chat, now)?;
        }
        for id in &self.links {
            store.set_thread_chat(id, &self.chat, now)?;
        }
        Ok(())
    }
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
            format!("orca send output has no chat id ({detail})"),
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

/// The chat a recorded send went to, wherever the record keeps the message.
fn receiving_chat(shown: &serde_json::Value) -> Option<String> {
    let handle = shown.get("to_handle").and_then(serde_json::Value::as_str);
    if let Some(chat) = handle.and_then(|handle| handle.strip_prefix(CHAT_HANDLE_PREFIX)) {
        return (!chat.is_empty()).then(|| chat.to_owned());
    }
    match shown {
        serde_json::Value::Object(fields) => fields.values().find_map(receiving_chat),
        serde_json::Value::Array(items) => items.iter().find_map(receiving_chat),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::author_role::AuthorRole;
    use crate::daemon::forwarded_message::{ThreadLink, ToldTo};
    use crate::daemon::open_questions::NO_OPEN_QUESTIONS;
    use crate::daemon::standing::Standing;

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

    const TOLD: ToldTo<'static> = ToldTo {
        standing: Standing::Opinion,
        open_questions: &NO_OPEN_QUESTIONS,
        event_json: r#"{"channel_id":"333","message_id":"444"}"#,
    };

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
            thread_link: ThreadLink::Settled,
            late_since: None,
            edited_at: None,
            has_text: true,
            attachments: &[],
            chat: None,
            in_its_chat: TOLD,
            in_a_new_chat: TOLD,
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
            "--retry-request",
            &request_id("444", "new"),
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

    #[test]
    fn request_id_is_a_uuid_of_the_message_and_the_chat() {
        let id = request_id("444", "chat-1");
        let groups: Vec<_> = id.split('-').map(str::len).collect();
        assert_eq!(groups, [8, 4, 4, 4, 12]);
        assert!(
            id.chars().all(|c| c == '-' || c.is_ascii_hexdigit()),
            "{id}"
        );
        assert_eq!(id, request_id("444", "chat-1"));
        assert_ne!(id, request_id("444", "new"));
        assert_ne!(id, request_id("445", "chat-1"));
    }
}
