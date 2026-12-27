//! Runs the local `orca` CLI for the Orca forward and waits for its stdout.
//! Unlike `on_message` (fire-and-forget through
//! [`super::hook_runner::HookRunner`]), the forward needs the CLI's answer:
//! a new chat's id is only known from the send result.

use std::io;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::unix::pipe;
use tokio::process::Command;

/// The CLI does not depend on its working directory, so it runs in a fixed
/// one and never waits on `workdirs` resolution.
const ORCA_DIR: &str = "/";

/// Upper bound for one CLI call. The call runs on the gateway event loop, so
/// a hung Orca app must not stall every other event for long. A normal send
/// takes about 0.1s.
const ORCA_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a call did not end in a zero exit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OrcaError {
    /// Orca could not take any message now, or failed without saying why. After
    /// a timeout the message may have arrived all the same.
    Unreachable(String),
    /// Orca answered and refused this call.
    Refused { code: String, message: String },
}

/// Codes `orca … --json` reports when the app is off or the bot takes nothing.
const UNREACHABLE_CODES: [&str; 4] = [
    "runtime_unavailable",
    "runtime_timeout",
    "bot_paused",
    "bots_disabled",
];

/// Seam for the `orca` CLI so the forward logic is testable without Orca.
pub(super) trait OrcaCli {
    /// Runs `argv` with `body` on stdin. `Ok` carries stdout of a zero exit.
    async fn run(&self, argv: &[String], body: &str) -> Result<String, OrcaError>;
}

/// Real [`OrcaCli`] backed by `tokio::process`.
pub(super) struct ProcessOrcaCli {
    timeout: Duration,
}

impl Default for ProcessOrcaCli {
    fn default() -> Self {
        Self {
            timeout: ORCA_TIMEOUT,
        }
    }
}

impl OrcaCli for ProcessOrcaCli {
    async fn run(&self, argv: &[String], body: &str) -> Result<String, OrcaError> {
        let (program, args) = argv
            .split_first()
            .expect("OrcaForward::command always puts the program first");
        let (stdin, mut writer, unwritten) = stdin_with(body.as_bytes())
            .await
            .map_err(|e| OrcaError::Unreachable(format!("failed to prepare stdin: {e}")))?;
        // Same rule as `on_message`: the bot token stays inside the daemon.
        let child = Command::new(program)
            .args(args)
            .env_remove("DISCORD_BOT_TOKEN")
            .current_dir(ORCA_DIR)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| OrcaError::Unreachable(format!("failed to spawn {program:?}: {e}")))?;
        let finished = async {
            // A CLI that exits without reading stdin closes the pipe; its exit
            // status below is the meaningful result, not the write error.
            let _ = writer.write_all(unwritten).await;
            drop(writer);
            child.wait_with_output().await
        };
        let output = tokio::time::timeout(self.timeout, finished)
            .await
            .map_err(|_| {
                OrcaError::Unreachable(format!("{program:?} timed out after {:?}", self.timeout))
            })?
            .map_err(|e| OrcaError::Unreachable(format!("failed to wait for {program:?}: {e}")))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() {
            return Ok(stdout);
        }
        let code = error_code(&stdout);
        let message = format!(
            "{program:?} exited with {} ({})",
            output.status,
            code.as_deref().unwrap_or("no error code")
        );
        Err(match code {
            Some(code) if !UNREACHABLE_CODES.contains(&code.as_str()) => {
                OrcaError::Refused { code, message }
            }
            _ => OrcaError::Unreachable(message),
        })
    }
}

/// A stdin that holds `body` before anything reads it. Orca takes what it read
/// before the end of the file as the whole message, so a daemon that dies after
/// starting the CLI must not leave it with less. A pipe holds 64 KiB; what did
/// not fit is returned with the writer.
async fn stdin_with(body: &[u8]) -> io::Result<(Stdio, pipe::Sender, &[u8])> {
    let (writer, reader) = pipe::pipe()?;
    // `try_write` does not even try before the pipe was seen to be writable.
    writer.writable().await?;
    let mut unwritten = body;
    while !unwritten.is_empty() {
        match writer.try_write(unwritten) {
            Ok(written) => unwritten = &unwritten[written..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        }
    }
    Ok((reader.into_blocking_fd()?.into(), writer, unwritten))
}

/// The `error.code` of the JSON a failed `orca … --json` prints on stdout. What
/// else it says is left out of every reason: the reasons are logged, and it may
/// quote the subject or the body.
fn error_code(stdout: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(stdout).ok()?;
    let code = value.pointer("/error/code")?.as_str()?;
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    (code.len() <= MAX_CODE_CHARS && code.chars().all(is_name)).then(|| code.to_owned())
}

const MAX_CODE_CHARS: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[tokio::test]
    async fn run_returns_stdout_and_feeds_the_body_on_stdin() {
        let out = ProcessOrcaCli::default()
            .run(&argv(&["sh", "-c", "echo got:; cat"]), "hello body")
            .await
            .unwrap();

        assert_eq!(out, "got:\nhello body");
    }

    #[tokio::test]
    async fn body_of_any_size_arrives_whole() {
        for size in [0, 1, 40_000, 65_536, 65_537, 1_000_000] {
            let body = "x".repeat(size);
            let out = ProcessOrcaCli::default()
                .run(&argv(&["wc", "-c"]), &body)
                .await
                .unwrap();
            assert_eq!(out.trim(), size.to_string());
        }
    }

    /// The daemon may die right after it started the CLI.
    #[tokio::test]
    async fn body_is_there_before_the_cli_starts() {
        let body = "x".repeat(60_000);
        let (stdin, writer, unwritten) = stdin_with(body.as_bytes()).await.unwrap();
        assert!(unwritten.is_empty());
        drop(writer);
        let out = Command::new("cat").stdin(stdin).output().await.unwrap();
        assert!(out.stdout == body.as_bytes());
    }

    async fn failure(cli: &ProcessOrcaCli, parts: &[&str]) -> OrcaError {
        cli.run(&argv(parts), "body").await.unwrap_err()
    }

    #[tokio::test]
    async fn refusal_carries_the_code_but_not_what_the_cli_said() {
        let script = r#"echo '{"ok":false,"error":{"code":"bot_chat_not_found","message":"no chat x"}}'; echo "no chat y" >&2; exit 1"#;
        let err = failure(&ProcessOrcaCli::default(), &["sh", "-c", script]).await;
        let OrcaError::Refused { code, message } = err else {
            panic!("{err:?} is a refusal");
        };
        assert_eq!(code, "bot_chat_not_found");
        assert!(message.contains("bot_chat_not_found"), "{message}");
        assert!(!message.contains("no chat"), "{message}");
    }

    #[tokio::test]
    async fn an_orca_that_is_off_hung_missing_or_broken_is_unreachable() {
        let hung = ProcessOrcaCli {
            timeout: Duration::from_millis(50),
        };
        let off =
            r#"echo '{"ok":false,"error":{"code":"runtime_unavailable","message":"off"}}'; exit 1"#;
        for (cli, parts) in [
            (&hung, &["sleep", "5"][..]),
            (&ProcessOrcaCli::default(), &["/nonexistent/orca"]),
            (&ProcessOrcaCli::default(), &["sh", "-c", off]),
            (&ProcessOrcaCli::default(), &["false"]),
        ] {
            let err = failure(cli, parts).await;
            assert!(matches!(err, OrcaError::Unreachable(_)), "{err:?}");
        }
    }

    #[tokio::test]
    async fn run_does_not_pass_the_bot_token_environment() {
        // SAFETY: see hook_runner's token test; tests touching this variable
        // only read it through child processes.
        unsafe { std::env::set_var("DISCORD_BOT_TOKEN", "leaked-token") };
        let out = ProcessOrcaCli::default()
            .run(
                &argv(&["sh", "-c", "printf %s \"${DISCORD_BOT_TOKEN:-absent}\""]),
                "",
            )
            .await;
        unsafe { std::env::remove_var("DISCORD_BOT_TOKEN") };

        assert_eq!(out.unwrap(), "absent");
    }

    #[tokio::test]
    async fn paused_bot_is_waited_for_like_an_orca_that_is_off() {
        for code in ["bot_paused", "bots_disabled", "runtime_unavailable"] {
            let script = format!(r#"echo '{{"ok":false,"error":{{"code":"{code}"}}}}'; exit 1"#);
            let result = ProcessOrcaCli::default()
                .run(&argv(&["sh", "-c", &script]), "")
                .await;
            assert!(
                matches!(result, Err(OrcaError::Unreachable(_))),
                "{code}: {result:?}"
            );
        }
    }
}
