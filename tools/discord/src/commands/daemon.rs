//! `daemon start|stop|status` — lifecycle management for the resident gateway
//! process. The CLI and daemon never talk directly; this module only manages
//! the OS process (spawn/detach, SIGTERM) and the pidfile that records it.
//!
//! Pidfile ownership: only the foreground runtime ([`run_foreground`]) ever
//! claims the pidfile, whether the user passed `--foreground` or
//! [`start_background`] spawned it as a detached child. The spawner's own
//! check is a fast rejection only; the lock in [`super::pidfile`] is what keeps
//! two daemons from running at once.
//!
//! The heavy I/O (spawn, gateway loop) is exercised end-to-end rather than
//! unit-tested.

use std::fs::File;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use std::os::unix::process::CommandExt;

use crate::common::config::{Config, load_config};
use crate::common::daemon_log;
use crate::common::http::HttpDiscordApi;
use crate::common::stderr::print_line;
use crate::common::store::AskStore;
use crate::daemon::{LOGS_TO_FILE_ENV, MessageTriggerSettings};
use crate::output::{
    AppError, DaemonStartData, DaemonStatusData, DaemonStopData, ErrorKind, Payload,
};

use super::pidfile::{
    DaemonState, PidfileLock, already_running, daemon_state, running_pid, unlocked_daemon_running,
};

/// How long `stop` waits for the daemon to exit after SIGTERM before reporting
/// failure, polled at [`STOP_POLL_INTERVAL`].
const STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const STOP_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// How long [`start_background`] waits for its spawned child to claim the
/// pidfile before reporting a startup failure.
const START_CONFIRM_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);
const START_CONFIRM_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Starts the daemon. With `foreground`, runs the gateway loop in this process
/// until SIGTERM; otherwise detaches a child running `--foreground` and records
/// its pid. `token` is already resolved (fail-fast happened in `main`) and is
/// handed to the child via the environment rather than the command line.
pub(crate) async fn run_daemon_start(
    db_path: &Path,
    pid_path: &Path,
    config_path: &Path,
    config_flag: Option<&str>,
    token: String,
    foreground: bool,
) -> Result<Payload, AppError> {
    if foreground {
        run_foreground(db_path, pid_path, config_path, token).await
    } else {
        start_background(pid_path, config_path, config_flag, &token).await
    }
}

/// The daemon runtime's single entry point regardless of how it was launched
/// (`--foreground` directly, or as [`start_background`]'s detached child).
/// Atomically claims the pidfile before touching the store or gateway, so a
/// second instance is rejected here rather than racing a spawner-side check.
/// Message-trigger settings are validated first so a bad `on_message` fails
/// before anything is claimed.
async fn run_foreground(
    db_path: &Path,
    pid_path: &Path,
    config_path: &Path,
    token: String,
) -> Result<Payload, AppError> {
    let config = load_config(config_path)?;
    warn_about_unknown_keys(config.as_ref());
    let message_trigger = message_trigger_settings(config.as_ref())?;
    let _pidfile = PidfileLock::acquire(pid_path)?;
    let api = daemon_api(&token);
    let store = AskStore::open(db_path)?;
    let log_path = std::env::var_os(LOGS_TO_FILE_ENV).map(|_| daemon_log::path_beside(pid_path));
    crate::daemon::run(&api, &store, token, message_trigger, log_path.as_deref()).await?;
    Ok(Payload::DaemonStart(DaemonStartData {
        pid: std::process::id(),
        foreground: true,
    }))
}

/// The daemon handles one event at a time, so a longer wait would hold up what
/// people write in every channel.
const LONGEST_WAIT: Duration = Duration::from_secs(3);

/// Its errors end up in the log file.
fn daemon_api(token: &str) -> HttpDiscordApi {
    HttpDiscordApi::new(token.to_owned())
        .without_bodies_in_errors()
        .waiting_at_most(LONGEST_WAIT)
}

fn warn_about_unknown_keys(config: Option<&Config>) {
    if let Some(warning) = config.and_then(Config::unknown_keys_warning) {
        print_line(format_args!("daemon: {warning}"));
    }
}

/// Derives the message-trigger settings from the loaded config. No config
/// file means the feature is off, the same as a config without `on_message`.
fn message_trigger_settings(
    config: Option<&Config>,
) -> Result<Option<MessageTriggerSettings>, AppError> {
    match config {
        Some(config) => MessageTriggerSettings::from_config(config),
        None => Ok(None),
    }
}

/// Spawns the detached child and waits for it to confirm it actually reached
/// a healthy state before reporting success; it never writes the pidfile
/// itself (see module doc). The pre-spawn liveness check here is a fast,
/// best-effort rejection for obvious duplicate calls — not the real guard,
/// which is the child's own [`PidfileLock`] once it reaches
/// [`run_foreground`].
async fn start_background(
    pid_path: &Path,
    config_path: &Path,
    config_flag: Option<&str>,
    token: &str,
) -> Result<Payload, AppError> {
    match daemon_state(pid_path)? {
        DaemonState::Stopped => {}
        DaemonState::Running(_) => return Err(already_running(pid_path)),
        DaemonState::Unlocked(pid) => return Err(unlocked_daemon_running(pid)),
    }
    // The detached child has nowhere to print what is wrong with the config.
    let config = load_config(config_path)?;
    warn_about_unknown_keys(config.as_ref());
    message_trigger_settings(config.as_ref())?;
    let log_path = daemon_log::path_beside(pid_path);
    let mut child = spawn_detached(config_flag, token, daemon_log::open(&log_path)?)?;
    let child_pid = child.id();
    confirm_child_started(
        pid_path,
        &mut child,
        child_pid,
        START_CONFIRM_BUDGET,
        START_CONFIRM_POLL_INTERVAL,
    )
    .await
    .map_err(|e| AppError {
        message: format!("{}; see {}", e.message, log_path.display()),
        ..e
    })?;
    Ok(Payload::DaemonStart(DaemonStartData {
        pid: child_pid,
        foreground: false,
    }))
}

/// Waits up to `budget` (polled every `poll_interval`) for the spawned child
/// to claim the pidfile in [`run_foreground`] — the spawner's only feedback that the child reached a
/// healthy state rather than dying immediately (bad token, config error).
/// Uses `child.try_wait()` (which reaps the child) rather than `kill(pid, 0)`
/// to detect an early exit: a child we never `wait()` on stays a zombie and
/// would otherwise still answer "alive" to a signal-0 probe.
async fn confirm_child_started(
    pid_path: &Path,
    child: &mut std::process::Child,
    child_pid: u32,
    budget: std::time::Duration,
    poll_interval: std::time::Duration,
) -> Result<(), AppError> {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if running_pid(pid_path)? == Some(child_pid as i32) {
            return Ok(());
        }
        if let Some(status) = child.try_wait().map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!("failed to check daemon child status: {e}"),
            )
        })? {
            return Err(AppError::new(
                ErrorKind::Internal,
                format!("daemon failed to start (child process exited early: {status})"),
            ));
        }
        if std::time::Instant::now() >= deadline {
            return Err(AppError::new(
                ErrorKind::Internal,
                format!("daemon did not confirm startup within {budget:?}"),
            ));
        }
        tokio::time::sleep(poll_interval).await;
    }
}

/// Re-execs this binary as `daemon start --foreground`, detached: stderr in
/// the log file, the rest null, and its own process group so it outlives the launching shell and its job
/// control. `--config` is forwarded; the token rides in the environment to keep
/// it out of the process table / shell history.
///
/// Returns the live [`std::process::Child`] handle (not just its pid) so the
/// caller can `try_wait()` on it — [`confirm_child_started`] needs that to
/// reliably detect an early exit rather than a zombie still answering
/// "alive" to a signal-0 probe.
fn spawn_detached(
    config_flag: Option<&str>,
    token: &str,
    log: File,
) -> Result<std::process::Child, AppError> {
    let exe = std::env::current_exe().map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("cannot locate current executable to spawn daemon: {e}"),
        )
    })?;
    let mut cmd = std::process::Command::new(exe);
    if let Some(cfg) = config_flag {
        cmd.arg("--config").arg(cfg);
    }
    cmd.arg("daemon").arg("start").arg("--foreground");
    cmd.env("DISCORD_BOT_TOKEN", token);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .env(LOGS_TO_FILE_ENV, "1");
    // pgid 0 => the child leads a fresh process group, detaching it from the
    // launcher's terminal job control.
    cmd.process_group(0);
    cmd.spawn().map_err(|e| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to spawn background daemon: {e}"),
        )
    })
}

/// Stops the running daemon: SIGTERM, then wait for it to let go of the pidfile.
/// Errors if no live daemon is recorded, or if it does not exit within
/// [`STOP_TIMEOUT`].
pub(crate) async fn run_daemon_stop(pid_path: &Path) -> Result<Payload, AppError> {
    let pid = match daemon_state(pid_path)? {
        DaemonState::Running(pid) => pid,
        DaemonState::Unlocked(pid) => return Err(unlocked_daemon_running(pid)),
        DaemonState::Stopped => {
            return Err(AppError::new(ErrorKind::Usage, "daemon is not running"));
        }
    };

    send_sigterm(pid)?;
    wait_for_exit(pid_path, pid).await?;
    Ok(Payload::DaemonStop(DaemonStopData {
        pid: pid as u32,
        stopped: true,
    }))
}

/// Reports whether the daemon is running (pidfile records a live pid) and how
/// many asks and undelivered messages are pending.
pub(crate) fn run_daemon_status(pid_path: &Path, db_path: &Path) -> Result<Payload, AppError> {
    let pid = running_pid(pid_path)?;
    let store = AskStore::open(db_path)?;
    Ok(Payload::DaemonStatus(DaemonStatusData {
        running: pid.is_some(),
        pid: pid.map(|p| p as u32),
        pending: store.count_pending()?,
        undelivered: store.count_undelivered()?,
        given_up: store.count_given_up()?,
    }))
}

/// Whether a live daemon is recorded in the pidfile — the fail-fast gate
/// `ask create` uses before sending a question nobody can answer (spec §4).
pub(crate) fn is_daemon_running(pid_path: &Path) -> Result<bool, AppError> {
    Ok(running_pid(pid_path)?.is_some())
}

async fn wait_for_exit(pid_path: &Path, pid: i32) -> Result<(), AppError> {
    let deadline = std::time::Instant::now() + STOP_TIMEOUT;
    while std::time::Instant::now() < deadline {
        if running_pid(pid_path)? != Some(pid) {
            return Ok(());
        }
        tokio::time::sleep(STOP_POLL_INTERVAL).await;
    }
    Err(AppError::new(
        ErrorKind::Internal,
        format!("daemon (pid {pid}) did not exit within {STOP_TIMEOUT:?} of SIGTERM"),
    ))
}

fn send_sigterm(pid: i32) -> Result<(), AppError> {
    let ret = unsafe { libc::kill(pid, libc::SIGTERM) };
    if ret == 0 {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Internal,
            format!(
                "failed to signal daemon pid {pid}: {}",
                std::io::Error::last_os_error()
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::pidfile::spawn_holder;
    use crate::common::config::parse_config;

    #[test]
    fn message_trigger_settings_come_from_the_config() {
        let config = parse_config(
            r#"{"issue_channels":["123"],"on_message":["/bin/hook"],"default_workdir":"/tmp"}"#,
        )
        .unwrap();

        let expected = MessageTriggerSettings::from_config(&config).unwrap();
        assert!(expected.is_some());
        assert_eq!(message_trigger_settings(Some(&config)).unwrap(), expected);
    }

    #[test]
    fn message_trigger_settings_reject_a_non_numeric_trigger_bot() {
        let config = parse_config(
            r#"{"on_message":["/bin/hook"],"default_workdir":"/tmp","trigger_bots":["helper"]}"#,
        )
        .unwrap();

        let err = message_trigger_settings(Some(&config))
            .expect_err("a non-numeric trigger_bots entry must fail at start");
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn message_trigger_settings_are_off_without_a_config_file() {
        assert_eq!(message_trigger_settings(None).unwrap(), None);
    }

    #[test]
    fn message_trigger_settings_reject_an_invalid_on_message() {
        let config = parse_config(r#"{"on_message":[]}"#).unwrap();

        let err = message_trigger_settings(Some(&config))
            .expect_err("an empty on_message must fail before the daemon claims anything");
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[test]
    fn message_trigger_settings_reject_on_message_without_a_workdir() {
        let config = parse_config(r#"{"on_message":["/bin/hook"]}"#).unwrap();

        let err = message_trigger_settings(Some(&config))
            .expect_err("a hook with nowhere to run must fail at start");
        assert_eq!(err.kind, ErrorKind::Config);
    }

    fn unique_daemon_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "areum-discord-daemon-stoptest-{}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn stop_ends_the_holder_and_reports_its_pid() {
        let dir = unique_daemon_dir("graceful");
        let pid_path = dir.join("daemon.pid");
        let mut child = spawn_holder(&pid_path, std::process::Command::new("sleep").arg("30"));

        let Payload::DaemonStop(data) = run_daemon_stop(&pid_path).await.unwrap() else {
            panic!("expected DaemonStop");
        };

        assert_eq!(data.pid, child.id());
        assert!(data.stopped);
        assert!(!is_daemon_running(&pid_path).unwrap());
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The recorded pid may belong to another program by now, so it must not
    /// be signalled.
    #[tokio::test]
    async fn stop_does_not_signal_a_leftover_pid() {
        let dir = unique_daemon_dir("leftover");
        let pid_path = dir.join("daemon.pid");
        let mut bystander = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&pid_path, bystander.id().to_string()).unwrap();

        let err = run_daemon_stop(&pid_path).await.unwrap_err();

        assert_eq!(err.kind, ErrorKind::Usage);
        assert!(bystander.try_wait().unwrap().is_none(), "still running");
        bystander.kill().unwrap();
        bystander.wait().unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn confirm_child_started_succeeds_once_the_child_holds_the_pidfile() {
        let dir = unique_daemon_dir("confirm-success");
        let pid_path = dir.join("daemon.pid");
        let mut child = spawn_holder(&pid_path, std::process::Command::new("sleep").arg("5"));
        let child_pid = child.id();

        confirm_child_started(
            &pid_path,
            &mut child,
            child_pid,
            std::time::Duration::from_millis(500),
            std::time::Duration::from_millis(10),
        )
        .await
        .expect("the child holds the pidfile");

        child.kill().ok();
        child.wait().ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn background_start_reports_what_is_wrong_with_the_config() {
        let dir = unique_daemon_dir("bad-config");
        std::fs::create_dir_all(&dir).unwrap();
        let config_path = dir.join("config.json");
        std::fs::write(
            &config_path,
            r#"{"channels":{"one":"1"},"on_message":[],"default_workdir":"/tmp"}"#,
        )
        .unwrap();

        let err = start_background(&dir.join("daemon.pid"), &config_path, None, "token")
            .await
            .unwrap_err();

        assert_eq!(err.kind, ErrorKind::Config);
        assert!(err.message.contains("on_message"), "{}", err.message);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A child that exits (e.g. a bad token / config error) before ever
    /// reaching [`PidfileLock::acquire`] must be reported as a startup failure
    /// rather than silently reported as a successful background start.
    #[tokio::test]
    async fn confirm_child_started_errors_when_child_exits_before_claiming_pidfile() {
        let dir = unique_daemon_dir("confirm-early-exit");
        let pid_path = dir.join("daemon.pid");
        let mut child = std::process::Command::new("false")
            .spawn()
            .expect("spawn a real child process that exits immediately");
        let child_pid = child.id();

        let err = confirm_child_started(
            &pid_path,
            &mut child,
            child_pid,
            std::time::Duration::from_millis(500),
            std::time::Duration::from_millis(10),
        )
        .await
        .expect_err("an early-exiting child must not be reported as a successful start");
        assert_eq!(err.kind, ErrorKind::Internal);
        assert!(err.message.contains("failed to start"));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A child that neither claims the pidfile nor exits within the budget
    /// (e.g. hung on a slow gateway handshake) must fail with a distinct
    /// "did not confirm" error rather than hanging the CLI invocation.
    #[tokio::test]
    async fn confirm_child_started_errors_when_budget_is_exhausted_with_child_still_alive() {
        let dir = unique_daemon_dir("confirm-budget-exhausted");
        let pid_path = dir.join("daemon.pid");
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn a real child process to stand in for a hung daemon");
        let child_pid = child.id();

        let err = confirm_child_started(
            &pid_path,
            &mut child,
            child_pid,
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(10),
        )
        .await
        .expect_err("exhausting the confirm budget must be reported, not hang forever");
        assert_eq!(err.kind, ErrorKind::Internal);
        assert!(err.message.contains("did not confirm startup"));

        child.kill().ok();
        child.wait().ok();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unreadable_response_is_not_quoted_in_the_daemons_errors() {
        let err = daemon_api("t").error_for_unreadable(br#"[{"content":"private words""#);
        assert!(!err.message.contains("private"), "{}", err.message);
    }

    #[test]
    fn daemon_does_not_stand_still_for_a_rate_limit() {
        assert_eq!(daemon_api("t").longest_wait_ms(), 3_000);
    }

    #[test]
    fn status_counts_what_waits_and_what_was_given_up() {
        use crate::common::store::{DeliveryEnd, NewDelivery};
        let dir = std::env::temp_dir().join(format!("areum-discord-status-{}", std::process::id()));
        let db = dir.join("discord.db");
        let store = AskStore::open(&db).unwrap();
        for id in ["1", "2", "3", "4"] {
            let delivery = NewDelivery {
                message_id: id.to_owned(),
                channel_id: "c1".to_owned(),
                guild_id: "g1".to_owned(),
                conversation_key: id.to_owned(),
                judgement: "{}".to_owned(),
                takes_replies: true,
            };
            store
                .accept_delivery(&delivery, "2026-11-25T00:00:00Z")
                .unwrap();
        }
        store.end_delivery("1", DeliveryEnd::Failed).unwrap();
        store.end_delivery("2", DeliveryEnd::Deleted).unwrap();

        let status = run_daemon_status(&dir.join("daemon.pid"), &db).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let Payload::DaemonStatus(status) = status else {
            panic!("{status:?}");
        };
        assert_eq!((status.undelivered, status.given_up), (2, 1));
    }
}
