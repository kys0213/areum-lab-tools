use clap::{Parser, Subcommand};

/// Discord bot CLI for AI agents: send, read, and wait for channel messages.
///
/// Output is human-readable text by default. Pass --json to emit the
/// machine-readable envelope; agents should always pass --json.
/// Token resolution order: --token flag > env DISCORD_BOT_TOKEN > config file.
#[derive(Parser, Debug)]
#[command(name = "discord", version, about)]
pub struct Cli {
    /// Bot token. Overrides DISCORD_BOT_TOKEN and the config file.
    #[arg(long, global = true)]
    pub token: Option<String>,

    /// Config path override (default: ~/.areum/discord/config.json).
    #[arg(long, global = true)]
    pub config: Option<String>,

    /// Emit machine-readable JSON envelope instead of human text.
    /// Agents should always pass this flag.
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Send a message to a channel (id or config alias).
    ///
    /// BODY is the message text. Omit BODY or pass '-' to read the whole
    /// message from stdin; with --file, an omitted BODY reads stdin only when
    /// it is redirected (not a terminal). --text is mutually exclusive with
    /// BODY (validated in-app, not by clap).
    Send {
        /// Channel id, or an alias defined in config.channels.
        channel: String,
        /// Message body. Omit or '-' to read stdin. Exclusive with --text.
        body: Option<String>,
        /// Message text. Exclusive with the BODY positional argument.
        #[arg(long)]
        text: Option<String>,
        /// Reply to the given message id in the same channel.
        #[arg(long = "reply-to")]
        reply_to: Option<String>,
        /// Attach a file by path; repeat up to 10 times.
        #[arg(long = "file")]
        files: Vec<String>,
        /// Split a body over 2000 characters into several messages instead of
        /// rejecting it. Files and --reply-to go on the first message only.
        #[arg(long)]
        split: bool,
        /// Orca chat id that gets the answers: replies to this message,
        /// messages in its thread and, for --listen-for seconds, plain
        /// messages in the channel. No bot mention is needed. Pass it on every
        /// post people should answer; without it only a mention starts a
        /// conversation. Needs the daemon and `on_message_orca`.
        #[arg(long = "orca-chat")]
        orca_chat: Option<String>,
        /// With --orca-chat: how many seconds to also take plain messages in
        /// the channel as answers (default 86400 = 24 hours, max 7 days). 0
        /// takes only replies and messages in the question's thread. Close a
        /// finished question early with `discord unlisten <MESSAGE_ID>`.
        #[arg(long = "listen-for", requires = "orca_chat")]
        listen_for: Option<u64>,
    },

    /// Create the local config file with a bot token (local setup only, no
    /// network call).
    ///
    /// Rejects an already-existing config file unless --force is passed, so
    /// a stray re-run can't silently clobber a saved token.
    Init {
        /// Bot token. WARNING: this value is left in shell history — prefer
        /// piping it via stdin instead, e.g. `echo "$TOKEN" | discord init`.
        #[arg(long)]
        token: Option<String>,
        /// Overwrite an existing config file. Preserves its `channels` field.
        #[arg(long)]
        force: bool,
    },

    /// Read recent messages from a channel (id or config alias).
    Read {
        /// Channel id, or an alias defined in config.channels.
        channel: String,
        /// Only return messages after this message id.
        #[arg(long)]
        after: Option<String>,
        /// Max messages to return (default 50, Discord max 100).
        #[arg(long, default_value_t = 50)]
        limit: u8,
    },

    /// Poll a channel until a new message arrives or the timeout elapses.
    ///
    /// Exits 0 on timeout with data.timed_out = true (a timeout is normal).
    Wait {
        /// Channel id, or an alias defined in config.channels.
        channel: String,
        /// Only consider messages after this message id.
        #[arg(long)]
        after: Option<String>,
        /// Total seconds to wait before giving up (default 60).
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Seconds between polls (default 5).
        #[arg(long, default_value_t = 5)]
        interval: u64,
        /// Max messages to return per poll (default 50, Discord max 100).
        #[arg(long, default_value_t = 50)]
        limit: u8,
    },

    /// Thread operations on a channel (id or config alias).
    #[command(subcommand)]
    Thread(ThreadCommand),

    /// Add the bot's emoji reaction to a message, or remove it with --remove.
    ///
    /// Needs the Add Reactions and Read Message History permissions.
    React {
        /// Channel id, or an alias defined in config.channels.
        channel: String,
        /// Id of the message to react to.
        message_id: String,
        /// A unicode emoji (e.g. ✅), or a custom emoji as name:id.
        emoji: String,
        /// Remove the bot's own reaction instead of adding it.
        #[arg(long)]
        remove: bool,
    },

    /// Stop taking plain messages as answers to a question sent with
    /// --orca-chat; replies to it and messages in its thread still arrive.
    /// With the id of a thread the chat only answered in, stop taking the
    /// messages of that thread.
    Unlisten {
        /// Id of the question message or the thread.
        message_id: String,
    },

    /// Manage the resident gateway daemon that answers HITL interactions.
    #[command(subcommand)]
    Daemon(DaemonCommand),

    /// Ask a human a question over Discord (buttons, optionally free text)
    /// and read back the answer.
    #[command(subcommand)]
    Ask(AskCommand),

    /// Run a local MCP (Model Context Protocol) server over Streamable HTTP.
    #[command(subcommand)]
    Mcp(McpCommand),
}

#[derive(Subcommand, Debug)]
pub enum McpCommand {
    /// Serve send/read/react/thread_create as MCP tools at /mcp in the
    /// foreground until SIGINT/SIGTERM. Holds no token: each request sends
    /// `Authorization: Bot <token>`, so one server fronts several bots.
    Serve {
        /// Loopback address to listen on (127.0.0.1 or [::1] only).
        #[arg(long, default_value = "127.0.0.1:8765")]
        listen: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum DaemonCommand {
    /// Start the daemon. Detaches to the background by default; --foreground
    /// runs the gateway loop in the current process.
    Start {
        /// Run in this process instead of detaching (used internally by the
        /// background launcher, and for debugging).
        #[arg(long)]
        foreground: bool,
    },
    /// Stop the running daemon via the pidfile (SIGTERM).
    Stop,
    /// Report whether the daemon is running and the pending-ask count.
    Status,
}

#[derive(Subcommand, Debug)]
pub enum AskCommand {
    /// Send a question with choice buttons (and optionally a free-text
    /// button) to a channel; returns the ask id immediately without waiting
    /// for an answer. Fails fast if the daemon is not running (spec §4) — a
    /// question nobody's listening for is never sent.
    Create {
        /// Channel id, or an alias defined in config.channels.
        channel: String,
        /// The question text, sent as the message body.
        question: String,
        /// Choice label; repeat 1-4 times (one action-row slot is reserved
        /// for --allow-text's button).
        #[arg(long = "option")]
        options: Vec<String>,
        /// Also accept a free-text answer via a modal.
        #[arg(long = "allow-text")]
        allow_text: bool,
        /// Only this Discord user id may answer; repeat to allow several.
        /// Omit to let anyone answer.
        #[arg(long = "allowed-user")]
        allowed_users: Vec<String>,
        /// Show the options as a multi-choice select menu (1-25 options);
        /// the answer's `value` is an array of the selected labels.
        #[arg(long = "multi-select")]
        multi_select: bool,
        /// Seconds until the ask expires unanswered (default 3600).
        #[arg(long, default_value_t = 3600)]
        timeout: u64,
        /// Orca chat id that gets the answer when a button is pressed or a text
        /// is submitted, and the replies to the question like `send --orca-chat
        /// --listen-for 0`. The chat is not told when the ask expires.
        #[arg(long = "orca-chat")]
        orca_chat: Option<String>,
    },
    /// Look up an ask's current state without blocking.
    Result {
        /// The ask id (the id of the question message).
        ask_id: String,
    },
    /// Poll an ask until it leaves `pending` or the poll budget elapses.
    ///
    /// Exits 0 on poll timeout with data.timed_out = true (a timeout is
    /// normal) — distinct from the ask's own `status: "timed_out"`, which
    /// means the ask's `--timeout` deadline passed unanswered.
    Wait {
        /// The ask id (the id of the question message).
        ask_id: String,
        /// Total seconds to poll before giving up (default 600).
        #[arg(long, default_value_t = 600)]
        timeout: u64,
        /// Seconds between polls (default 5).
        #[arg(long, default_value_t = 5)]
        interval: u64,
    },
}

#[derive(Subcommand, Debug)]
pub enum ThreadCommand {
    /// Create a thread on a channel, or on a specific message with
    /// --from-message.
    Create {
        /// Channel id, or an alias defined in config.channels.
        channel: String,
        /// Thread name.
        #[arg(long)]
        name: String,
        /// Create the thread from this existing message id instead of a
        /// standalone channel thread.
        #[arg(long = "from-message")]
        from_message: Option<String>,
    },
}

impl Command {
    /// Stable command name used as the `command` field in the JSON envelope.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Send { .. } => "send",
            Command::Init { .. } => "init",
            Command::Read { .. } => "read",
            Command::Wait { .. } => "wait",
            Command::Thread(_) => "thread",
            Command::React { .. } => "react",
            Command::Unlisten { .. } => "unlisten",
            Command::Daemon(_) => "daemon",
            Command::Ask(_) => "ask",
            Command::Mcp(_) => "mcp",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_parses_body_positional() {
        let cli = Cli::try_parse_from(["discord", "send", "123", "hello world"]).unwrap();
        match cli.command {
            Command::Send {
                channel,
                body,
                text,
                reply_to,
                files,
                split: _,
                orca_chat: _,
                listen_for: _,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(body.as_deref(), Some("hello world"));
                assert_eq!(text, None);
                assert_eq!(reply_to, None);
                assert!(files.is_empty());
            }
            other => panic!("expected Send, got {other:?}"),
        }
    }

    #[test]
    fn send_parses_text_flag() {
        let cli = Cli::try_parse_from(["discord", "send", "123", "--text", "hi"]).unwrap();
        match cli.command {
            Command::Send {
                channel,
                body,
                text,
                reply_to,
                files,
                split: _,
                orca_chat: _,
                listen_for: _,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(body, None);
                assert_eq!(text.as_deref(), Some("hi"));
                assert_eq!(reply_to, None);
                assert!(files.is_empty());
            }
            other => panic!("expected Send, got {other:?}"),
        }
    }

    #[test]
    fn send_parses_reply_to_flag() {
        let cli =
            Cli::try_parse_from(["discord", "send", "123", "hello", "--reply-to", "999"]).unwrap();
        match cli.command {
            Command::Send {
                channel,
                body,
                text,
                reply_to,
                files,
                split: _,
                orca_chat: _,
                listen_for: _,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(body.as_deref(), Some("hello"));
                assert_eq!(text, None);
                assert_eq!(reply_to.as_deref(), Some("999"));
                assert!(files.is_empty());
            }
            other => panic!("expected Send, got {other:?}"),
        }
    }

    #[test]
    fn send_split_flag_defaults_off_and_parses_on() {
        let off = Cli::try_parse_from(["discord", "send", "123", "hi"]).unwrap();
        let on = Cli::try_parse_from(["discord", "send", "123", "-", "--split", "--json"]).unwrap();
        match (off.command, on.command) {
            (Command::Send { split: off, .. }, Command::Send { split: on, .. }) => {
                assert!(!off);
                assert!(on);
            }
            other => panic!("expected Send, got {other:?}"),
        }
    }

    #[test]
    fn send_collects_repeated_file_flags_in_order() {
        let cli = Cli::try_parse_from([
            "discord", "send", "123", "hi", "--file", "a.png", "--file", "b.txt",
        ])
        .unwrap();
        match cli.command {
            Command::Send { files, .. } => {
                assert_eq!(files, vec!["a.png".to_owned(), "b.txt".to_owned()]);
            }
            other => panic!("expected Send, got {other:?}"),
        }
    }

    #[test]
    fn mcp_serve_defaults_to_loopback_port_8765_and_accepts_override() {
        let cli = Cli::try_parse_from(["discord", "mcp", "serve"]).unwrap();
        let Command::Mcp(McpCommand::Serve { listen }) = cli.command else {
            panic!("expected mcp serve");
        };
        assert_eq!(listen, "127.0.0.1:8765");
        let cli =
            Cli::try_parse_from(["discord", "mcp", "serve", "--listen", "[::1]:9000"]).unwrap();
        let Command::Mcp(McpCommand::Serve { listen }) = cli.command else {
            panic!("expected mcp serve");
        };
        assert_eq!(listen, "[::1]:9000");
    }

    #[test]
    fn read_uses_default_limit_when_omitted() {
        let cli = Cli::try_parse_from(["discord", "read", "123"]).unwrap();
        match cli.command {
            Command::Read {
                channel,
                after,
                limit,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(after, None);
                assert_eq!(limit, 50);
            }
            other => panic!("expected Read, got {other:?}"),
        }
    }

    #[test]
    fn read_parses_after_and_limit_overrides() {
        let cli = Cli::try_parse_from(["discord", "read", "123", "--after", "99", "--limit", "10"])
            .unwrap();
        match cli.command {
            Command::Read {
                channel,
                after,
                limit,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(after.as_deref(), Some("99"));
                assert_eq!(limit, 10);
            }
            other => panic!("expected Read, got {other:?}"),
        }
    }

    #[test]
    fn wait_uses_default_timeout_interval_and_limit_when_omitted() {
        let cli = Cli::try_parse_from(["discord", "wait", "123"]).unwrap();
        match cli.command {
            Command::Wait {
                channel,
                after,
                timeout,
                interval,
                limit,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(after, None);
                assert_eq!(timeout, 60);
                assert_eq!(interval, 5);
                assert_eq!(limit, 50);
            }
            other => panic!("expected Wait, got {other:?}"),
        }
    }

    #[test]
    fn wait_parses_all_overrides() {
        let cli = Cli::try_parse_from([
            "discord",
            "wait",
            "123",
            "--after",
            "5",
            "--timeout",
            "30",
            "--interval",
            "2",
            "--limit",
            "20",
        ])
        .unwrap();
        match cli.command {
            Command::Wait {
                channel,
                after,
                timeout,
                interval,
                limit,
            } => {
                assert_eq!(channel, "123");
                assert_eq!(after.as_deref(), Some("5"));
                assert_eq!(timeout, 30);
                assert_eq!(interval, 2);
                assert_eq!(limit, 20);
            }
            other => panic!("expected Wait, got {other:?}"),
        }
    }

    #[test]
    fn global_flags_apply_alongside_subcommand() {
        let cli = Cli::try_parse_from(["discord", "--json", "--token", "abc", "send", "123", "hi"])
            .unwrap();
        assert!(cli.json);
        assert_eq!(cli.token.as_deref(), Some("abc"));
        assert_eq!(cli.command.name(), "send");
    }

    #[test]
    fn json_flag_parses_after_subcommand_and_args() {
        // --json is global=true, so it must parse in both positions;
        // global_flags_apply_alongside_subcommand above only covers the
        // pre-subcommand position.
        let cli = Cli::try_parse_from(["discord", "send", "123", "hi", "--json"]).unwrap();
        assert!(cli.json);
        assert_eq!(cli.command.name(), "send");
    }

    #[test]
    fn human_flag_is_rejected_as_unknown() {
        // --human was removed once human text became the default output —
        // clap must reject it as an unknown flag rather than ignoring it.
        assert!(Cli::try_parse_from(["discord", "--human", "send", "123", "hi"]).is_err());
    }

    #[test]
    fn missing_subcommand_is_a_usage_error() {
        assert!(Cli::try_parse_from(["discord"]).is_err());
    }

    #[test]
    fn reply_to_flag_is_rejected_on_read() {
        // --reply-to is send-only; clap must reject it on read as an unknown
        // argument rather than silently accepting and ignoring it.
        assert!(Cli::try_parse_from(["discord", "read", "123", "--reply-to", "999"]).is_err());
    }

    #[test]
    fn reply_to_flag_is_rejected_on_wait() {
        assert!(Cli::try_parse_from(["discord", "wait", "123", "--reply-to", "999"]).is_err());
    }

    #[test]
    fn init_defaults_no_token_no_force() {
        let cli = Cli::try_parse_from(["discord", "init"]).unwrap();
        match cli.command {
            Command::Init { token, force } => {
                assert_eq!(token, None);
                assert!(!force);
            }
            other => panic!("expected Init, got {other:?}"),
        }
    }

    #[test]
    fn init_parses_token_flag() {
        let cli = Cli::try_parse_from(["discord", "init", "--token", "abc"]).unwrap();
        match cli.command {
            Command::Init { token, force } => {
                assert_eq!(token.as_deref(), Some("abc"));
                assert!(!force);
            }
            other => panic!("expected Init, got {other:?}"),
        }
    }

    #[test]
    fn init_parses_force_flag() {
        let cli = Cli::try_parse_from(["discord", "init", "--force"]).unwrap();
        match cli.command {
            Command::Init { token, force } => {
                assert_eq!(token, None);
                assert!(force);
            }
            other => panic!("expected Init, got {other:?}"),
        }
        assert_eq!(
            Cli::try_parse_from(["discord", "init"])
                .unwrap()
                .command
                .name(),
            "init"
        );
    }

    #[test]
    fn init_parses_token_and_force_together() {
        let cli = Cli::try_parse_from(["discord", "init", "--token", "abc", "--force"]).unwrap();
        match cli.command {
            Command::Init { token, force } => {
                assert_eq!(token.as_deref(), Some("abc"));
                assert!(force);
            }
            other => panic!("expected Init, got {other:?}"),
        }
    }

    #[test]
    fn force_flag_is_rejected_on_send() {
        // --force is init-only; clap must reject it on send as an unknown
        // argument rather than silently accepting and ignoring it.
        assert!(Cli::try_parse_from(["discord", "send", "123", "hi", "--force"]).is_err());
    }

    #[test]
    fn react_parses_positionals_and_remove_flag() {
        let cli =
            Cli::try_parse_from(["discord", "react", "dev", "42", "✅", "--remove", "--json"])
                .unwrap();
        assert_eq!(cli.command.name(), "react");
        assert!(cli.json);
        match cli.command {
            Command::React {
                channel,
                message_id,
                emoji,
                remove,
            } => {
                assert_eq!(channel, "dev");
                assert_eq!(message_id, "42");
                assert_eq!(emoji, "✅");
                assert!(remove);
            }
            other => panic!("expected React, got {other:?}"),
        }
    }

    #[test]
    fn react_requires_an_emoji() {
        assert!(Cli::try_parse_from(["discord", "react", "dev", "42"]).is_err());
    }

    #[test]
    fn thread_create_parses_name_flag() {
        let cli =
            Cli::try_parse_from(["discord", "thread", "create", "123", "--name", "topic"]).unwrap();
        match cli.command {
            Command::Thread(ThreadCommand::Create {
                channel,
                name,
                from_message,
            }) => {
                assert_eq!(channel, "123");
                assert_eq!(name, "topic");
                assert_eq!(from_message, None);
            }
            other => panic!("expected Thread(Create), got {other:?}"),
        }
        assert_eq!(
            Cli::try_parse_from(["discord", "thread", "create", "123", "--name", "topic"])
                .unwrap()
                .command
                .name(),
            "thread"
        );
    }

    #[test]
    fn thread_create_parses_from_message_flag() {
        let cli = Cli::try_parse_from([
            "discord",
            "thread",
            "create",
            "123",
            "--name",
            "topic",
            "--from-message",
            "999",
        ])
        .unwrap();
        match cli.command {
            Command::Thread(ThreadCommand::Create {
                channel,
                name,
                from_message,
            }) => {
                assert_eq!(channel, "123");
                assert_eq!(name, "topic");
                assert_eq!(from_message.as_deref(), Some("999"));
            }
            other => panic!("expected Thread(Create), got {other:?}"),
        }
    }

    #[test]
    fn thread_create_requires_name_flag() {
        assert!(Cli::try_parse_from(["discord", "thread", "create", "123"]).is_err());
    }

    #[test]
    fn thread_create_json_flag_parses_after_subcommand_and_args() {
        let cli = Cli::try_parse_from([
            "discord", "thread", "create", "123", "--name", "topic", "--json",
        ])
        .unwrap();
        assert!(cli.json);
        assert_eq!(cli.command.name(), "thread");
    }

    #[test]
    fn daemon_start_defaults_to_background() {
        let cli = Cli::try_parse_from(["discord", "daemon", "start"]).unwrap();
        match cli.command {
            Command::Daemon(DaemonCommand::Start { foreground }) => assert!(!foreground),
            other => panic!("expected Daemon(Start), got {other:?}"),
        }
        assert_eq!(
            Cli::try_parse_from(["discord", "daemon", "start"])
                .unwrap()
                .command
                .name(),
            "daemon"
        );
    }

    #[test]
    fn daemon_start_parses_foreground_flag() {
        let cli = Cli::try_parse_from(["discord", "daemon", "start", "--foreground"]).unwrap();
        match cli.command {
            Command::Daemon(DaemonCommand::Start { foreground }) => assert!(foreground),
            other => panic!("expected Daemon(Start), got {other:?}"),
        }
    }

    #[test]
    fn daemon_stop_and_status_parse() {
        assert!(matches!(
            Cli::try_parse_from(["discord", "daemon", "stop"])
                .unwrap()
                .command,
            Command::Daemon(DaemonCommand::Stop)
        ));
        assert!(matches!(
            Cli::try_parse_from(["discord", "daemon", "status"])
                .unwrap()
                .command,
            Command::Daemon(DaemonCommand::Status)
        ));
    }

    #[test]
    fn daemon_requires_a_subcommand() {
        assert!(Cli::try_parse_from(["discord", "daemon"]).is_err());
    }

    #[test]
    fn foreground_flag_is_rejected_on_daemon_stop() {
        // --foreground is start-only; clap must reject it on stop.
        assert!(Cli::try_parse_from(["discord", "daemon", "stop", "--foreground"]).is_err());
    }

    #[test]
    fn ask_create_parses_options_and_defaults() {
        let cli = Cli::try_parse_from([
            "discord", "ask", "create", "123", "proceed?", "--option", "yes", "--option", "no",
        ])
        .unwrap();
        match cli.command {
            Command::Ask(AskCommand::Create {
                channel,
                question,
                options,
                allow_text,
                allowed_users,
                multi_select,
                timeout,
                orca_chat,
            }) => {
                assert_eq!(orca_chat, None);
                assert_eq!(channel, "123");
                assert_eq!(question, "proceed?");
                assert_eq!(options, vec!["yes".to_owned(), "no".to_owned()]);
                assert!(!allow_text);
                assert!(allowed_users.is_empty());
                assert!(!multi_select);
                assert_eq!(timeout, 3600);
            }
            other => panic!("expected Ask(Create), got {other:?}"),
        }
        assert_eq!(
            Cli::try_parse_from([
                "discord", "ask", "create", "123", "proceed?", "--option", "yes",
            ])
            .unwrap()
            .command
            .name(),
            "ask"
        );
    }

    #[test]
    fn ask_create_parses_allow_text_and_timeout_overrides() {
        let cli = Cli::try_parse_from([
            "discord",
            "ask",
            "create",
            "123",
            "proceed?",
            "--option",
            "yes",
            "--allow-text",
            "--timeout",
            "30",
            "--orca-chat",
            "chat-a",
        ])
        .unwrap();
        match cli.command {
            Command::Ask(AskCommand::Create {
                allow_text,
                timeout,
                orca_chat,
                ..
            }) => {
                assert_eq!(orca_chat.as_deref(), Some("chat-a"));
                assert!(allow_text);
                assert_eq!(timeout, 30);
            }
            other => panic!("expected Ask(Create), got {other:?}"),
        }
    }

    #[test]
    fn ask_create_parses_repeated_allowed_user_and_multi_select() {
        let cli = Cli::try_parse_from([
            "discord",
            "ask",
            "create",
            "123",
            "pick",
            "--option",
            "a",
            "--option",
            "b",
            "--allowed-user",
            "111",
            "--allowed-user",
            "222",
            "--multi-select",
        ])
        .unwrap();
        match cli.command {
            Command::Ask(AskCommand::Create {
                allowed_users,
                multi_select,
                ..
            }) => {
                assert_eq!(allowed_users, vec!["111".to_owned(), "222".to_owned()]);
                assert!(multi_select);
            }
            other => panic!("expected Ask(Create), got {other:?}"),
        }
    }

    #[test]
    fn ask_result_parses_ask_id() {
        let cli = Cli::try_parse_from(["discord", "ask", "result", "555"]).unwrap();
        match cli.command {
            Command::Ask(AskCommand::Result { ask_id }) => assert_eq!(ask_id, "555"),
            other => panic!("expected Ask(Result), got {other:?}"),
        }
    }

    #[test]
    fn ask_wait_uses_default_timeout_and_interval_when_omitted() {
        let cli = Cli::try_parse_from(["discord", "ask", "wait", "555"]).unwrap();
        match cli.command {
            Command::Ask(AskCommand::Wait {
                ask_id,
                timeout,
                interval,
            }) => {
                assert_eq!(ask_id, "555");
                assert_eq!(timeout, 600);
                assert_eq!(interval, 5);
            }
            other => panic!("expected Ask(Wait), got {other:?}"),
        }
    }

    #[test]
    fn ask_wait_parses_timeout_and_interval_overrides() {
        let cli = Cli::try_parse_from([
            "discord",
            "ask",
            "wait",
            "555",
            "--timeout",
            "60",
            "--interval",
            "2",
        ])
        .unwrap();
        match cli.command {
            Command::Ask(AskCommand::Wait {
                timeout, interval, ..
            }) => {
                assert_eq!(timeout, 60);
                assert_eq!(interval, 2);
            }
            other => panic!("expected Ask(Wait), got {other:?}"),
        }
    }

    #[test]
    fn ask_requires_a_subcommand() {
        assert!(Cli::try_parse_from(["discord", "ask"]).is_err());
    }

    #[test]
    fn ask_create_requires_channel_and_question() {
        assert!(Cli::try_parse_from(["discord", "ask", "create"]).is_err());
    }

    #[test]
    fn config_flag_overrides_default_path() {
        // --config is global=true and independent of the chosen subcommand;
        // this exercises it against init, which is the command that consumes
        // the resolved path.
        let cli = Cli::try_parse_from([
            "discord",
            "--config",
            "/tmp/custom-config.json",
            "init",
            "--token",
            "abc",
        ])
        .unwrap();
        assert_eq!(cli.config.as_deref(), Some("/tmp/custom-config.json"));
        assert_eq!(cli.command.name(), "init");
    }

    #[test]
    fn send_reads_the_orca_chat_and_the_listen_window() {
        let cli = Cli::try_parse_from([
            "discord",
            "send",
            "c1",
            "의견 주세요",
            "--orca-chat",
            "chat-a",
            "--listen-for",
            "3600",
        ])
        .unwrap();
        let Command::Send {
            orca_chat,
            listen_for,
            ..
        } = cli.command
        else {
            panic!("expected Send");
        };
        assert_eq!(orca_chat.as_deref(), Some("chat-a"));
        assert_eq!(listen_for, Some(3600));
    }

    #[test]
    fn listen_for_without_an_orca_chat_is_a_usage_error() {
        let err = Cli::try_parse_from(["discord", "send", "c1", "q", "--listen-for", "60"]);
        assert!(err.is_err());
    }
}
