use serde::{Deserialize, Serialize};

use crate::common::api::{Attachment, Message};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendData {
    pub message_id: String,
    pub channel_id: String,
    pub timestamp: String,
    /// Always serialized, even empty — agents should see the same shape on
    /// every send response regardless of whether attachments were sent.
    pub attachments: Vec<Attachment>,
}

/// `send --split` result: one entry per message sent, in send order. Each
/// entry has the same shape as a plain send's `data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendSplitData {
    pub messages: Vec<SendData>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadData {
    pub channel_id: String,
    pub count: usize,
    /// Value to pass as `--after` on the next call. `null` when there is no
    /// newer cursor; never omitted.
    pub cursor: Option<String>,
    pub messages: Vec<Message>,
}

/// `init` never echoes the token — only the path it wrote and whether the
/// file was newly created vs. overwritten with `--force`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitData {
    pub path: String,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitData {
    pub channel_id: String,
    pub count: usize,
    pub cursor: Option<String>,
    /// True when the poll budget elapsed with no new message (still exit 0).
    pub timed_out: bool,
    pub messages: Vec<Message>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadData {
    pub thread_id: String,
    pub name: String,
}

/// `react` result. `removed` is false for an added reaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactData {
    pub channel_id: String,
    pub message_id: String,
    pub emoji: String,
    pub removed: bool,
}

/// `unlisten` result. `stopped` is false when the question was not collecting
/// plain messages (any more).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlistenData {
    pub message_id: String,
    pub stopped: bool,
}

/// `daemon start` result. `foreground` distinguishes a background launch
/// (reports the detached child's pid) from a foreground run (reports this
/// process's pid, emitted on graceful shutdown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStartData {
    pub pid: u32,
    pub foreground: bool,
}

/// `daemon stop` result — the pid that was signalled and confirmed exited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStopData {
    pub pid: u32,
    pub stopped: bool,
}

/// `daemon status` result. `pid` is present only when a live daemon is
/// recorded; `pending` is the outstanding-ask backlog either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatusData {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub pending: usize,
    /// Messages accepted for Orca that have not arrived yet.
    pub undelivered: usize,
    /// Messages of the last 30 days that were given up.
    pub given_up: usize,
}

/// `mcp serve` result, printed after the server shut down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServeData {
    pub url: String,
}

/// `ask create` result. `status` is always `"pending"` — a freshly created
/// ask cannot be anything else — but is carried as a field (rather than
/// omitted) so the shape matches `ask result`'s status-bearing envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskCreateData {
    pub ask_id: String,
    pub status: String,
    pub channel_id: String,
}

/// An ask's current state, shared by `ask result` and (embedded in)
/// `ask wait`. Internally tagged on `status` so each lifecycle state
/// serializes with exactly the fields the spec promises for it — a pending
/// ask carries no answer fields, one that never got one carries none either.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AskResultData {
    Pending {
        ask_id: String,
    },
    Answered {
        ask_id: String,
        kind: String,
        /// A string, except `kind = "multi_choice"` where it is an array of
        /// the selected labels.
        value: serde_json::Value,
        answered_by: String,
        answered_at: String,
    },
    TimedOut {
        ask_id: String,
    },
}

/// `ask wait` result: the ask's state plus a *separate* `timed_out` flag for
/// the wait's own poll budget. Deliberately distinct from
/// `AskResultData::TimedOut`'s `status` — that one means the ask's own
/// deadline passed; this one means `wait` gave up polling while the ask was
/// (and still is) `pending`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskWaitData {
    #[serde(flatten)]
    pub result: AskResultData,
    pub timed_out: bool,
}

/// Command result payload. `untagged` so each variant serializes as its inner
/// object directly under the envelope `data` key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Payload {
    Send(SendData),
    SendSplit(SendSplitData),
    Init(InitData),
    Read(ReadData),
    Wait(WaitData),
    Thread(ThreadData),
    React(ReactData),
    Unlisten(UnlistenData),
    DaemonStart(DaemonStartData),
    DaemonStop(DaemonStopData),
    DaemonStatus(DaemonStatusData),
    AskCreate(AskCreateData),
    AskResult(AskResultData),
    AskWait(AskWaitData),
    McpServe(McpServeData),
}

impl Payload {
    // Called from `crate::output::render`, the parent module.
    pub(super) fn to_human(&self) -> String {
        match self {
            Payload::Send(d) => {
                let mut text = format!(
                    "sent message {} to channel {} at {}",
                    d.message_id, d.channel_id, d.timestamp
                );
                if !d.attachments.is_empty() {
                    text.push('\n');
                    text.push_str(&format_attachment_filenames(&d.attachments));
                }
                text
            }
            Payload::SendSplit(d) => {
                let mut text = format!("sent {} messages", d.messages.len());
                for m in &d.messages {
                    text.push_str(&format!(
                        "\n{} (channel {} at {})",
                        m.message_id, m.channel_id, m.timestamp
                    ));
                    if !m.attachments.is_empty() {
                        text.push('\n');
                        text.push_str(&format_attachment_filenames(&m.attachments));
                    }
                }
                text
            }
            Payload::Init(d) => format!("config written: {}", d.path),
            Payload::Read(d) => format!(
                "channel {}: {} message(s){}\n{}",
                d.channel_id,
                d.count,
                cursor_hint(&d.cursor),
                format_messages(&d.messages)
            ),
            Payload::Wait(d) if d.timed_out => {
                format!("channel {}: timed out, no new messages", d.channel_id)
            }
            Payload::Wait(d) => format!(
                "channel {}: {} new message(s){}\n{}",
                d.channel_id,
                d.count,
                cursor_hint(&d.cursor),
                format_messages(&d.messages)
            ),
            Payload::Thread(d) => format!("created thread {} \"{}\"", d.thread_id, d.name),
            Payload::React(d) if d.removed => format!(
                "removed reaction {} from message {} in channel {}",
                d.emoji, d.message_id, d.channel_id
            ),
            Payload::React(d) => format!(
                "added reaction {} to message {} in channel {}",
                d.emoji, d.message_id, d.channel_id
            ),
            Payload::Unlisten(d) if d.stopped => format!(
                "stopped taking plain messages as answers to {}",
                d.message_id
            ),
            Payload::Unlisten(d) => format!("{} was not taking plain messages", d.message_id),
            Payload::DaemonStart(d) if d.foreground => {
                format!("daemon exited (pid {})", d.pid)
            }
            Payload::DaemonStart(d) => {
                format!("daemon started in background (pid {})", d.pid)
            }
            Payload::DaemonStop(d) => format!("daemon stopped (pid {})", d.pid),
            Payload::DaemonStatus(d) if d.running => format!(
                "daemon running (pid {}), {} pending ask(s), {} undelivered message(s), {} given up",
                d.pid.unwrap_or(0),
                d.pending,
                d.undelivered,
                d.given_up
            ),
            Payload::DaemonStatus(d) => {
                format!(
                    "daemon not running, {} pending ask(s), {} undelivered message(s), {} given up",
                    d.pending, d.undelivered, d.given_up
                )
            }
            Payload::McpServe(d) => format!("mcp server at {} stopped", d.url),
            Payload::AskCreate(d) => format!(
                "ask {} created in channel {} ({})",
                d.ask_id, d.channel_id, d.status
            ),
            Payload::AskResult(d) => format_ask_result(d),
            Payload::AskWait(d) if d.timed_out => {
                format!("{} (wait poll timed out)", format_ask_result(&d.result))
            }
            Payload::AskWait(d) => format_ask_result(&d.result),
        }
    }
}

fn format_ask_result(result: &AskResultData) -> String {
    match result {
        AskResultData::Pending { ask_id } => format!("ask {ask_id}: pending"),
        AskResultData::Answered {
            ask_id,
            kind,
            value,
            answered_by,
            answered_at,
        } => format!(
            "ask {ask_id}: answered by {answered_by} ({kind}): {} at {answered_at}",
            format_answer_value(value)
        ),
        AskResultData::TimedOut { ask_id } => format!("ask {ask_id}: timed out, no answer"),
    }
}

/// Strings print bare; a multi-choice array prints its labels comma-joined.
fn format_answer_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map_or_else(|| item.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn cursor_hint(cursor: &Option<String>) -> String {
    match cursor {
        Some(c) => format!(" (next --after {c})"),
        None => String::new(),
    }
}

fn format_messages(messages: &[Message]) -> String {
    messages
        .iter()
        .map(format_message)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Human output lists attachment filenames only — the CDN `url` is exposed
/// in JSON output alone (see docs §5).
fn format_attachment_filenames(attachments: &[Attachment]) -> String {
    let names: Vec<&str> = attachments.iter().map(|a| a.filename.as_str()).collect();
    format!("attachments: {}", names.join(", "))
}

fn format_message(message: &Message) -> String {
    let bot = if message.author.bot { " (bot)" } else { "" };
    let mut line = format!(
        "[{}] {}{}: {}",
        message.timestamp, message.author.username, bot, message.content
    );
    if !message.attachments.is_empty() {
        line.push('\n');
        line.push_str(&format_attachment_filenames(&message.attachments));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::api::{Attachment, Author, Message};
    use crate::output::{Sink, render};

    fn sample_message() -> Message {
        Message {
            id: "10".into(),
            channel_id: "chan".into(),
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

    fn sample_attachment() -> Attachment {
        Attachment {
            id: "a1".into(),
            filename: "photo.png".into(),
            size: 1024,
            url: "https://cdn.discordapp.com/attachments/1/a1/photo.png".into(),
            content_type: Some("image/png".into()),
        }
    }

    #[test]
    fn human_init_success_renders_readable_text_without_token() {
        let payload = Payload::Init(InitData {
            path: "/home/user/.areum/discord/config.json".into(),
            created: true,
        });
        let (sink, text, code) = render("init", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "config written: /home/user/.areum/discord/config.json"
        );
    }

    #[test]
    fn init_output_never_contains_token_value_in_human_or_json() {
        // InitData structurally carries only path/created — this asserts the
        // no-token-leak contract holds for both render modes.
        fn init_payload() -> Payload {
            Payload::Init(InitData {
                path: "/home/user/.areum/discord/config.json".into(),
                created: true,
            })
        }
        let secret = "super-secret-token-value";
        let (_, human, _) = render("init", &Ok(init_payload()), false);
        let (_, json, _) = render("init", &Ok(init_payload()), true);
        assert!(!human.contains(secret));
        assert!(!json.contains(secret));
    }

    #[test]
    fn human_send_success_renders_readable_text() {
        let payload = Payload::Send(SendData {
            message_id: "123".into(),
            channel_id: "456".into(),
            timestamp: "2024-01-01T00:00:00Z".into(),
            attachments: vec![],
        });
        let (sink, text, code) = render("send", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "sent message 123 to channel 456 at 2024-01-01T00:00:00Z"
        );
    }

    #[test]
    fn human_send_success_with_attachments_lists_filenames_not_urls() {
        let payload = Payload::Send(SendData {
            message_id: "123".into(),
            channel_id: "456".into(),
            timestamp: "2024-01-01T00:00:00Z".into(),
            attachments: vec![
                sample_attachment(),
                Attachment {
                    id: "a2".into(),
                    filename: "notes.txt".into(),
                    size: 42,
                    url: "https://cdn.discordapp.com/attachments/1/a2/notes.txt".into(),
                    content_type: None,
                },
            ],
        });
        let (_, text, code) = render("send", &Ok(payload), false);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "sent message 123 to channel 456 at 2024-01-01T00:00:00Z\nattachments: photo.png, notes.txt"
        );
        assert!(!text.contains("cdn.discordapp.com"));
    }

    #[test]
    fn human_read_success_renders_readable_text() {
        let payload = Payload::Read(ReadData {
            channel_id: "c".into(),
            count: 1,
            cursor: Some("10".into()),
            messages: vec![sample_message()],
        });
        let (_, text, code) = render("read", &Ok(payload), false);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "channel c: 1 message(s) (next --after 10)\n[2024-01-01T00:00:00Z] alice: hi"
        );
    }

    #[test]
    fn human_wait_new_messages_renders_readable_text() {
        let payload = Payload::Wait(WaitData {
            channel_id: "c".into(),
            count: 1,
            cursor: None,
            timed_out: false,
            messages: vec![sample_message()],
        });
        let (_, text, code) = render("wait", &Ok(payload), false);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "channel c: 1 new message(s)\n[2024-01-01T00:00:00Z] alice: hi"
        );
    }

    #[test]
    fn human_read_success_with_attachment_lists_filename_not_url() {
        let mut message = sample_message();
        message.attachments = vec![sample_attachment()];
        let payload = Payload::Read(ReadData {
            channel_id: "c".into(),
            count: 1,
            cursor: Some("10".into()),
            messages: vec![message],
        });
        let (_, text, code) = render("read", &Ok(payload), false);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "channel c: 1 message(s) (next --after 10)\n[2024-01-01T00:00:00Z] alice: hi\nattachments: photo.png"
        );
        assert!(!text.contains("cdn.discordapp.com"));
    }

    #[test]
    fn human_read_success_without_attachments_is_unchanged() {
        let payload = Payload::Read(ReadData {
            channel_id: "c".into(),
            count: 1,
            cursor: Some("10".into()),
            messages: vec![sample_message()],
        });
        let (_, text, _) = render("read", &Ok(payload), false);
        assert_eq!(
            text,
            "channel c: 1 message(s) (next --after 10)\n[2024-01-01T00:00:00Z] alice: hi"
        );
    }

    #[test]
    fn human_wait_timeout_renders_readable_text() {
        let payload = Payload::Wait(WaitData {
            channel_id: "c".into(),
            count: 0,
            cursor: None,
            timed_out: true,
            messages: vec![],
        });
        let (sink, text, code) = render("wait", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
        assert_eq!(text, "channel c: timed out, no new messages");
    }

    #[test]
    fn human_ask_create_renders_readable_text() {
        let payload = Payload::AskCreate(AskCreateData {
            ask_id: "111".into(),
            status: "pending".into(),
            channel_id: "222".into(),
        });
        let (sink, text, code) = render("ask", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
        assert_eq!(text, "ask 111 created in channel 222 (pending)");
    }

    #[test]
    fn human_ask_result_pending_renders_readable_text() {
        let payload = Payload::AskResult(AskResultData::Pending {
            ask_id: "111".into(),
        });
        let (_, text, _) = render("ask", &Ok(payload), false);
        assert_eq!(text, "ask 111: pending");
    }

    #[test]
    fn human_ask_result_multi_choice_joins_labels() {
        let payload = Payload::AskResult(AskResultData::Answered {
            ask_id: "111".into(),
            kind: "multi_choice".into(),
            value: serde_json::json!(["a", "b"]),
            answered_by: "u1".into(),
            answered_at: "2024-01-01T00:00:00Z".into(),
        });
        let (_, text, _) = render("ask", &Ok(payload), false);
        assert_eq!(
            text,
            "ask 111: answered by u1 (multi_choice): a, b at 2024-01-01T00:00:00Z"
        );
    }

    #[test]
    fn human_ask_result_answered_renders_readable_text() {
        let payload = Payload::AskResult(AskResultData::Answered {
            ask_id: "111".into(),
            kind: "choice".into(),
            value: "yes".into(),
            answered_by: "u1".into(),
            answered_at: "2024-01-01T00:00:00Z".into(),
        });
        let (_, text, _) = render("ask", &Ok(payload), false);
        assert_eq!(
            text,
            "ask 111: answered by u1 (choice): yes at 2024-01-01T00:00:00Z"
        );
    }

    #[test]
    fn human_ask_result_timed_out_renders_readable_text() {
        let payload = Payload::AskResult(AskResultData::TimedOut {
            ask_id: "111".into(),
        });
        let (_, text, _) = render("ask", &Ok(payload), false);
        assert_eq!(text, "ask 111: timed out, no answer");
    }

    #[test]
    fn human_ask_wait_poll_timeout_is_distinct_from_ask_timed_out_status() {
        // The wait poll giving up (`timed_out: true`) while the ask is still
        // pending must read differently from the ask's own terminal
        // `timed_out` status — this pins that distinction in human output.
        let poll_gave_up = Payload::AskWait(AskWaitData {
            result: AskResultData::Pending {
                ask_id: "111".into(),
            },
            timed_out: true,
        });
        let (_, text, _) = render("ask", &Ok(poll_gave_up), false);
        assert_eq!(text, "ask 111: pending (wait poll timed out)");

        let ask_expired = Payload::AskWait(AskWaitData {
            result: AskResultData::TimedOut {
                ask_id: "111".into(),
            },
            timed_out: false,
        });
        let (_, text, _) = render("ask", &Ok(ask_expired), false);
        assert_eq!(text, "ask 111: timed out, no answer");
    }

    #[test]
    fn human_react_renders_added_and_removed() {
        let added = ReactData {
            channel_id: "chan1".into(),
            message_id: "msg1".into(),
            emoji: "✅".into(),
            removed: false,
        };
        let removed = ReactData {
            removed: true,
            ..added.clone()
        };
        let (_, text, _) = render("react", &Ok(Payload::React(added)), false);
        assert_eq!(text, "added reaction ✅ to message msg1 in channel chan1");
        let (_, text, _) = render("react", &Ok(Payload::React(removed)), false);
        assert_eq!(
            text,
            "removed reaction ✅ from message msg1 in channel chan1"
        );
    }

    #[test]
    fn human_thread_success_renders_readable_text() {
        let payload = Payload::Thread(ThreadData {
            thread_id: "111".into(),
            name: "discussion".into(),
        });
        let (sink, text, code) = render("thread", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
        assert_eq!(text, "created thread 111 \"discussion\"");
    }

    #[test]
    fn human_read_success_routes_to_stdout() {
        let payload = Payload::Read(ReadData {
            channel_id: "c".into(),
            count: 1,
            cursor: Some("10".into()),
            messages: vec![sample_message()],
        });
        let (sink, _, code) = render("read", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
    }

    #[test]
    fn human_wait_success_routes_to_stdout() {
        let payload = Payload::Wait(WaitData {
            channel_id: "c".into(),
            count: 1,
            cursor: None,
            timed_out: false,
            messages: vec![sample_message()],
        });
        let (sink, _, code) = render("wait", &Ok(payload), false);
        assert_eq!(sink, Sink::Stdout);
        assert_eq!(code, 0);
    }

    #[test]
    fn human_wait_success_with_attachment_lists_filename_not_url() {
        // Regression coverage matching the send/read filename-not-url
        // contract, but for wait specifically — no prior test exercised
        // this combination.
        let mut message = sample_message();
        message.attachments = vec![sample_attachment()];
        let payload = Payload::Wait(WaitData {
            channel_id: "c".into(),
            count: 1,
            cursor: Some("20".into()),
            timed_out: false,
            messages: vec![message],
        });
        let (_, text, code) = render("wait", &Ok(payload), false);
        assert_eq!(code, 0);
        assert_eq!(
            text,
            "channel c: 1 new message(s) (next --after 20)\n[2024-01-01T00:00:00Z] alice: hi\nattachments: photo.png"
        );
        assert!(!text.contains("cdn.discordapp.com"));
    }
}
