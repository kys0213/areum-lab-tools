//! Runs a command for a detected message (the `on_message` hook or the Orca
//! forward): spawns the argv without a shell, writes its stdin, and never waits on
//! the daemon's event loop. A detached reaper thread writes stdin, closes it,
//! and `wait()`s the child so finished hooks do not linger as zombies.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::common::error::{AppError, ErrorKind};

use super::log::log;

/// Set for a daemon whose stderr is the log file.
pub(crate) const LOGS_TO_FILE_ENV: &str = "DISCORD_DAEMON_LOGS_TO_FILE";

/// Seam for the external process launch so the message trigger can be tested
/// with a fake. `Err` means the command could not be started at all; anything
/// that goes wrong after a successful start (stdin write, non-zero exit) is
/// reported asynchronously on stderr by the implementation.
pub(super) trait HookRunner {
    fn run(&self, argv: &[String], workdir: &Path, stdin_line: String) -> Result<(), AppError>;
}

/// Real [`HookRunner`] backed by `std::process`. stdout is discarded so a
/// chatty hook cannot interleave with the daemon's own stdout output; stderr
/// goes to the terminal of a foreground daemon only: a hook may print what it
/// was given, and the log file must not hold what people wrote.
pub(super) struct ProcessHookRunner;

impl HookRunner for ProcessHookRunner {
    fn run(&self, argv: &[String], workdir: &Path, stdin_line: String) -> Result<(), AppError> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| AppError::new(ErrorKind::Config, "command argv must not be empty"))?;
        // The hook is arbitrary user code; it must not see the bot token the
        // daemon may carry in its own environment.
        let mut child = Command::new(program)
            .args(args)
            .env_remove("DISCORD_BOT_TOKEN")
            .env_remove(LOGS_TO_FILE_ENV)
            .current_dir(workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(if std::env::var_os(LOGS_TO_FILE_ENV).is_some() {
                Stdio::null()
            } else {
                Stdio::inherit()
            })
            .spawn()
            .map_err(|e| {
                AppError::new(
                    ErrorKind::Internal,
                    format!("failed to spawn command {program:?}: {e}"),
                )
            })?;
        let mut stdin = child
            .stdin
            .take()
            .expect("stdin was configured as Stdio::piped() above");
        let label = program.clone();
        // A dedicated thread (not the event loop) owns the blocking stdin write
        // and `wait()`: a hook that never reads stdin must not stall the daemon.
        std::thread::Builder::new()
            .name("message-command-reaper".to_owned())
            .spawn(move || {
                if let Err(e) = stdin.write_all(stdin_line.as_bytes()) {
                    log!("command {label:?}: failed to write stdin: {e}");
                }
                drop(stdin);
                match child.wait() {
                    Ok(status) if !status.success() => {
                        log!("command {label:?} exited with {status}");
                    }
                    Ok(_) => {}
                    Err(e) => log!("command {label:?}: wait failed: {e}"),
                }
            })
            .map(|_| ())
            .map_err(|e| {
                AppError::new(
                    ErrorKind::Internal,
                    format!("failed to start command reaper thread: {e}"),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "areum-discord-hook-runner-{}-{label}",
            std::process::id()
        ))
    }

    fn wait_for_file(path: &std::path::Path) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(contents) = std::fs::read_to_string(path)
                && contents.ends_with('\n')
            {
                return contents;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "hook output never appeared at {}",
                path.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn here() -> std::path::PathBuf {
        std::env::current_dir().unwrap()
    }

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn run_delivers_stdin_line_to_the_command_without_a_shell_wrapper() {
        let out = unique_path("stdin");
        let _ = std::fs::remove_file(&out);
        let script = format!("cat > {}", out.display());

        ProcessHookRunner
            .run(
                &argv(&["sh", "-c", &script]),
                &here(),
                "{\"a\":1}\n".to_owned(),
            )
            .expect("a valid command must start");

        assert_eq!(wait_for_file(&out), "{\"a\":1}\n");
        std::fs::remove_file(&out).ok();
    }

    /// Pins the "no shell" contract: each argv element reaches the program as
    /// one argument, so spaces and shell metacharacters are never re-parsed.
    #[test]
    fn run_passes_arguments_verbatim_without_shell_interpretation() {
        let out = unique_path("verbatim-out");
        let injected = unique_path("verbatim-injected");
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_file(&injected);
        let script = format!("printf '%s\\n' \"$0\" > {}", out.display());
        let hostile = format!("a b;touch {}", injected.display());

        ProcessHookRunner
            .run(
                &argv(&["sh", "-c", &script, &hostile]),
                &here(),
                String::new(),
            )
            .expect("a valid command must start");

        assert_eq!(wait_for_file(&out), format!("{hostile}\n"));
        assert!(
            !injected.exists(),
            "a shell metacharacter inside an argument must not run a command"
        );
        std::fs::remove_file(&out).ok();
    }

    /// The daemon itself runs with the bot token in its environment (the
    /// background spawner passes it that way); a hook must not inherit it.
    #[test]
    fn run_does_not_pass_the_bot_token_environment_to_the_hook() {
        let out = unique_path("token-env");
        let _ = std::fs::remove_file(&out);
        let script = format!(
            "printf '%s\\n' \"${{DISCORD_BOT_TOKEN-unset}}\" > {}",
            out.display()
        );

        // The variable lives only for the synchronous spawn inside `run` and
        // is removed right after, so no other test observes it. No other test
        // depends on DISCORD_BOT_TOKEN being absent.
        // SAFETY: std serializes `set_var`/`remove_var` with its own env reads
        // (including `Command::spawn`), and no test calls into C code that
        // reads the environment directly.
        unsafe { std::env::set_var("DISCORD_BOT_TOKEN", "leaked-token") };
        let result = ProcessHookRunner.run(&argv(&["sh", "-c", &script]), &here(), String::new());
        unsafe { std::env::remove_var("DISCORD_BOT_TOKEN") };
        result.expect("a valid command must start");

        assert_eq!(wait_for_file(&out), "unset\n");
        std::fs::remove_file(&out).ok();
    }

    #[test]
    fn run_returns_err_when_the_program_cannot_be_spawned() {
        let err = ProcessHookRunner
            .run(
                &argv(&["/nonexistent/areum-discord-hook"]),
                &here(),
                "{}\n".to_owned(),
            )
            .expect_err("a missing program must be reported, not panic");
        assert_eq!(err.kind, ErrorKind::Internal);
        assert!(err.message.contains("failed to spawn"));
    }

    #[test]
    fn run_returns_ok_without_waiting_when_the_command_later_exits_non_zero() {
        // The non-zero exit is only logged by the reaper thread; the caller
        // (the event loop) sees a successful start and keeps going.
        ProcessHookRunner
            .run(&argv(&["sh", "-c", "exit 3"]), &here(), "{}\n".to_owned())
            .expect("a started command is Ok even if it fails later");
    }

    #[test]
    fn run_does_not_block_on_a_long_running_command() {
        let started = std::time::Instant::now();
        ProcessHookRunner
            .run(&argv(&["sleep", "2"]), &here(), "{}\n".to_owned())
            .unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn run_rejects_an_empty_argv() {
        let err = ProcessHookRunner
            .run(&[], &here(), "{}\n".to_owned())
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn run_executes_the_command_in_the_given_directory() {
        let dir = unique_path("cwd-dir");
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let out = unique_path("cwd-out");
        let _ = std::fs::remove_file(&out);
        let script = format!("pwd > {}", out.display());

        ProcessHookRunner
            .run(&argv(&["sh", "-c", &script]), &dir, String::new())
            .expect("a valid command must start");

        let printed = wait_for_file(&out);
        let printed = std::fs::canonicalize(printed.trim_end()).unwrap();
        assert_eq!(printed, dir);
        std::fs::remove_file(&out).ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    const CHILD_ENV: &str = "DISCORD_TEST_RUNS_A_LOUD_HOOK";

    /// What this very test, run again with these settings, prints on stderr
    /// while its hook prints what it was given.
    fn stderr_of_a_loud_hook(logs_to_file: bool) -> String {
        let done = unique_path(&format!("loud-{logs_to_file}"));
        let _ = std::fs::remove_file(&done);
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "--nocapture"])
            .arg("daemon::hook_runner::tests::what_a_hook_prints_stays_out_of_the_log_file")
            .env(CHILD_ENV, &done)
            .env_remove(LOGS_TO_FILE_ENV);
        if logs_to_file {
            child.env(LOGS_TO_FILE_ENV, "1");
        }
        let output = child.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        std::fs::remove_file(&done).unwrap();
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    #[test]
    fn what_a_hook_prints_stays_out_of_the_log_file() {
        if let Some(done) = std::env::var_os(CHILD_ENV) {
            let done = std::path::PathBuf::from(done);
            let script = format!("cat >&2; echo done > {}", done.display());
            ProcessHookRunner
                .run(
                    &argv(&["sh", "-c", &script]),
                    &here(),
                    "private words\n".to_owned(),
                )
                .unwrap();
            wait_for_file(&done);
            return;
        }
        assert!(stderr_of_a_loud_hook(false).contains("private words"));
        assert!(!stderr_of_a_loud_hook(true).contains("private words"));
    }
}
