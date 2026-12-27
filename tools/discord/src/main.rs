mod cli;
mod commands;
mod common;
mod daemon;
mod mcp;
mod output;

use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use clap::Parser;

use cli::{AskCommand, Cli, Command, DaemonCommand, McpCommand, ThreadCommand};
use commands::TokioSleeper;
use common::config;
use common::http::HttpDiscordApi;
use output::{AppError, Payload, Sink};

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let command_name = cli.command.name();
    let json = cli.json;

    let result = run(cli).await;
    let (sink, line, code) = output::render(command_name, &result, json);
    match sink {
        Sink::Stdout => println!("{line}"),
        Sink::Stderr => eprintln!("{line}"),
    }
    std::process::exit(code);
}

/// Wires config/token resolution to the HTTP client and dispatches to the
/// command handlers. Pure delegation — no business logic lives here.
///
/// `init` is dispatched before token resolution: it is exactly the command
/// that creates a missing token file, so it must not require one to already
/// exist (unlike send/read/wait, which are network calls and do).
async fn run(cli: Cli) -> Result<Payload, AppError> {
    let config_path = match &cli.config {
        Some(path) => PathBuf::from(path),
        None => config::default_config_path()?,
    };

    match cli.command {
        Command::Init { token, force } => commands::run_init(
            &config_path,
            token.as_deref(),
            force,
            read_stdin,
            || config_path.exists(),
            || config::load_config(&config_path),
            |cfg| config::write_config_file(&config_path, cfg),
        ),
        Command::Send {
            channel,
            body,
            text,
            reply_to,
            files,
            split,
            orca_chat,
            listen_for,
        } => {
            let mut reply_link = orca_chat
                .map(|chat| reply_link(&config_path, &chat, listen_for))
                .transpose()?;
            let (api, channels) = authenticated_api(&config_path, cli.token.as_deref())?;
            let channel_id = config::resolve_channel(&channel, &channels);
            if reply_link.is_some() {
                let listed = config::load_config(&config_path)?
                    .map(|cfg| cfg.listed_channels())
                    .unwrap_or_default();
                commands::ensure_answers_are_heard(&api, &channel_id, &listed).await?;
            }
            let body = commands::body_or_redirected_stdin(
                body.as_deref(),
                text.as_deref(),
                !files.is_empty(),
                std::io::stdin().is_terminal(),
            );
            let sent = if split {
                commands::run_send_split(
                    &api,
                    &channel_id,
                    body,
                    text.as_deref(),
                    reply_to.as_deref(),
                    &files,
                    read_stdin,
                    |p| std::fs::read(p),
                    |sent| reply_link.as_mut().map_or(Ok(()), |link| link.record(sent)),
                )
                .await
            } else {
                commands::run_send(
                    &api,
                    &channel_id,
                    body,
                    text.as_deref(),
                    reply_to.as_deref(),
                    &files,
                    read_stdin,
                    |p| std::fs::read(p),
                )
                .await
            }?;
            if let (Payload::Send(data), Some(link)) = (&sent, &mut reply_link) {
                link.record(data)?;
            }
            Ok(sent)
        }
        Command::Read {
            channel,
            after,
            limit,
        } => {
            let (api, channels) = authenticated_api(&config_path, cli.token.as_deref())?;
            let channel_id = config::resolve_channel(&channel, &channels);
            commands::run_read(&api, &channel_id, after.as_deref(), limit).await
        }
        Command::Wait {
            channel,
            after,
            timeout,
            interval,
            limit,
        } => {
            let (api, channels) = authenticated_api(&config_path, cli.token.as_deref())?;
            let channel_id = config::resolve_channel(&channel, &channels);
            let sleeper = TokioSleeper;
            commands::run_wait(
                &api,
                &sleeper,
                &channel_id,
                after.as_deref(),
                timeout,
                interval,
                limit,
            )
            .await
        }
        Command::Thread(ThreadCommand::Create {
            channel,
            name,
            from_message,
        }) => {
            let (api, channels) = authenticated_api(&config_path, cli.token.as_deref())?;
            let channel_id = config::resolve_channel(&channel, &channels);
            commands::run_thread_create(&api, &channel_id, &name, from_message.as_deref()).await
        }
        Command::React {
            channel,
            message_id,
            emoji,
            remove,
        } => {
            let (api, channels) = authenticated_api(&config_path, cli.token.as_deref())?;
            let channel_id = config::resolve_channel(&channel, &channels);
            commands::run_react(&api, &channel_id, &message_id, &emoji, remove).await
        }
        Command::Daemon(daemon_cmd) => {
            let db_path = config::default_db_path()?;
            let pid_path = config::default_pid_path()?;
            match daemon_cmd {
                DaemonCommand::Start { foreground } => {
                    // Resolve the token up front so a missing token fails fast
                    // before spawning anything (spec §4: no unanswerable asks).
                    let token = resolve_token(&config_path, cli.token.as_deref())?;
                    commands::run_daemon_start(
                        &db_path,
                        &pid_path,
                        &config_path,
                        cli.config.as_deref(),
                        token,
                        foreground,
                    )
                    .await
                }
                DaemonCommand::Stop => commands::run_daemon_stop(&pid_path).await,
                DaemonCommand::Status => commands::run_daemon_status(&pid_path, &db_path),
            }
        }
        Command::Ask(cmd @ AskCommand::Create { .. }) => {
            let (api, channels) = authenticated_api(&config_path, cli.token.as_deref())?;
            let req = ask_create_request(cmd, &channels);
            let db_path = config::default_db_path()?;
            let pid_path = config::default_pid_path()?;
            commands::run_ask_create(
                &api,
                &db_path,
                || commands::is_daemon_running(&pid_path),
                &req,
            )
            .await
        }
        // No token resolution: the MCP server takes the bot token from each
        // request's Authorization header, never from config.
        Command::Mcp(McpCommand::Serve { listen }) => commands::run_mcp_serve(&listen).await,
        Command::Ask(AskCommand::Result { ask_id }) => {
            let db_path = config::default_db_path()?;
            commands::run_ask_result(&db_path, &ask_id)
        }
        Command::Ask(AskCommand::Wait {
            ask_id,
            timeout,
            interval,
        }) => {
            let db_path = config::default_db_path()?;
            let sleeper = TokioSleeper;
            commands::run_ask_wait(&db_path, &sleeper, &ask_id, timeout, interval).await
        }
    }
}

fn reply_link(
    config_path: &std::path::Path,
    chat_id: &str,
    listen_for: Option<u64>,
) -> Result<commands::ReplyLink, AppError> {
    let forwards_to_orca =
        config::load_config(config_path)?.is_some_and(|cfg| cfg.on_message_orca.is_some());
    let pid_path = config::default_pid_path()?;
    commands::ReplyLink::prepare(
        &config::default_db_path()?,
        chat_id,
        listen_for,
        forwards_to_orca,
        || commands::is_daemon_running(&pid_path),
    )
}

/// Maps the parsed `ask create` arguments onto the command-layer request,
/// resolving the channel alias. Kept pure so tests can pin every flag's path.
fn ask_create_request(
    cmd: AskCommand,
    channels: &std::collections::HashMap<String, String>,
) -> commands::AskCreateRequest {
    let AskCommand::Create {
        channel,
        question,
        options,
        allow_text,
        allowed_users,
        multi_select,
        timeout,
    } = cmd
    else {
        unreachable!("caller matches AskCommand::Create before delegating");
    };
    commands::AskCreateRequest {
        channel_id: config::resolve_channel(&channel, channels),
        question,
        options,
        allow_text,
        allowed_users,
        multi_select,
        timeout_secs: timeout,
    }
}

/// Loads config and resolves the bot token (flag > env > config file) for
/// the network-calling commands (send/read/wait). Not used by `init`, which
/// creates the config file rather than reading a token out of it.
fn authenticated_api(
    config_path: &std::path::Path,
    token_flag: Option<&str>,
) -> Result<(HttpDiscordApi, std::collections::HashMap<String, String>), AppError> {
    let cfg = config::load_config(config_path)?.unwrap_or_default();
    let env_token = std::env::var("DISCORD_BOT_TOKEN").ok();
    let token = config::resolve_token(token_flag, env_token.as_deref(), cfg.token.as_deref())?;
    Ok((HttpDiscordApi::new(token), cfg.channels))
}

/// Resolves just the bot token (flag > env > config file) without building an
/// HTTP client — the daemon needs the raw token string for both the gateway
/// connection and the detached child's environment.
fn resolve_token(
    config_path: &std::path::Path,
    token_flag: Option<&str>,
) -> Result<String, AppError> {
    let cfg = config::load_config(config_path)?.unwrap_or_default();
    let env_token = std::env::var("DISCORD_BOT_TOKEN").ok();
    config::resolve_token(token_flag, env_token.as_deref(), cfg.token.as_deref())
}

fn read_stdin() -> std::io::Result<String> {
    let mut buffer = String::new();
    std::io::stdin().read_to_string(&mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exercises the full `--config` wiring in `run()`: init must create the
    /// file at the override path, not `default_config_path()`. The command
    /// layer only tests `run_init` with an already-resolved path — this is
    /// the one seam that actually derives that path from the CLI flag.
    #[tokio::test]
    async fn init_creates_config_at_config_flag_override_path() {
        let dir = std::env::temp_dir().join(format!(
            "areum-discord-main-init-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("override-config.json");

        let cli = Cli {
            token: None,
            config: Some(path.display().to_string()),
            json: false,
            command: Command::Init {
                token: Some("mytoken".to_owned()),
                force: false,
            },
        };

        let payload = run(cli).await.unwrap();
        match payload {
            Payload::Init(data) => {
                assert_eq!(data.path, path.display().to_string());
                assert!(data.created);
            }
            other => panic!("expected Init, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"token":"mytoken"}"#
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn ask_create_request_carries_every_cli_flag() {
        let cli = Cli::try_parse_from([
            "discord",
            "ask",
            "create",
            "alias",
            "배포할까요?",
            "--option",
            "A",
            "--option",
            "B",
            "--allow-text",
            "--allowed-user",
            "111",
            "--allowed-user",
            "222",
            "--multi-select",
            "--timeout",
            "90",
        ])
        .unwrap();
        let Command::Ask(cmd) = cli.command else {
            panic!("expected ask command");
        };
        let channels = std::collections::HashMap::from([("alias".to_owned(), "999".to_owned())]);

        let req = ask_create_request(cmd, &channels);

        assert_eq!(
            req,
            commands::AskCreateRequest {
                channel_id: "999".to_owned(),
                question: "배포할까요?".to_owned(),
                options: vec!["A".to_owned(), "B".to_owned()],
                allow_text: true,
                allowed_users: vec!["111".to_owned(), "222".to_owned()],
                multi_select: true,
                timeout_secs: 90,
            }
        );
    }
}
