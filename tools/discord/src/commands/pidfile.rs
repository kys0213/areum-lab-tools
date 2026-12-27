//! The daemon's pidfile. The daemon holds an exclusive lock on it for as long
//! as it lives, and the lock, not the recorded pid, says whether it runs: the
//! kernel drops the lock when the process dies, while a pid left behind by a
//! killed daemon may belong to another program by the time it is read.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::output::{AppError, ErrorKind};

/// How long to wait out the short moments another process is between taking
/// the lock and writing its pid, or is only probing the lock.
const SETTLE_BUDGET: Duration = Duration::from_millis(500);
const SETTLE_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Held by the running daemon. Dropping it clears the pid and frees the lock.
/// The file itself stays: unlinking it would let two daemons lock two
/// different files at the same path.
#[derive(Debug)]
pub(super) struct PidfileLock {
    file: File,
}

impl PidfileLock {
    /// Claims the pidfile for this process; a usage error when a daemon
    /// already holds it.
    pub(super) fn acquire(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| io_error("create directory for", path, e))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| io_error("open", path, e))?;
        let deadline = Instant::now() + SETTLE_BUDGET;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(SETTLE_POLL_INTERVAL);
                }
                Err(TryLockError::WouldBlock) => return Err(already_running(path)),
                Err(TryLockError::Error(e)) => return Err(io_error("lock", path, e)),
            }
        }
        // Read before the pid is overwritten: it is the only trace of a daemon
        // that does not lock.
        refuse_unlocked_daemon(path)?;
        file.set_len(0)
            .and_then(|()| write!(file, "{}", std::process::id()))
            .map_err(|e| io_error("write", path, e))?;
        Ok(Self { file })
    }
}

impl Drop for PidfileLock {
    fn drop(&mut self) {
        if let Err(e) = self.file.set_len(0) {
            eprintln!("daemon: failed to clear the pidfile on exit: {e}");
        }
    }
}

/// The pid of the daemon holding the pidfile, or `None` when nobody does.
pub(super) fn running_pid(path: &Path) -> Result<Option<i32>, AppError> {
    let deadline = Instant::now() + SETTLE_BUDGET;
    loop {
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_error("open", path, e)),
        };
        match file.try_lock_shared() {
            Ok(()) => return Ok(None),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(io_error("probe", path, e)),
        }
        let mut contents = String::new();
        file.read_to_string(&mut contents)
            .map_err(|e| io_error("read", path, e))?;
        // A daemon that just took the lock overwrites the pid a killed one left.
        // Only a pid that stays is the holder's.
        std::thread::sleep(SETTLE_POLL_INTERVAL);
        let settled = std::fs::read_to_string(path).map_err(|e| io_error("read", path, e))?;
        if let Some(pid) = parse_pid(&contents).filter(|_| contents == settled) {
            return Ok(Some(pid));
        }
        if Instant::now() >= deadline {
            return Err(AppError::new(
                ErrorKind::Internal,
                format!("pidfile {} is locked but records no pid", path.display()),
            ));
        }
    }
}

/// Fails when the recorded pid is a daemon of a version that does not lock the
/// pidfile. Starting beside it would handle every message
/// twice and lose its pid. Call it only when nobody holds the lock.
pub(super) fn refuse_unlocked_daemon(path: &Path) -> Result<(), AppError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_error("read", path, e)),
    };
    match parse_pid(&contents) {
        Some(pid) if is_another_process(pid) && is_daemon_command(&command_of(pid)?) => {
            Err(AppError::new(
                ErrorKind::Usage,
                format!(
                    "a daemon of version 0.10.0 or older is still running (pid {pid}); \
                 stop it with `kill {pid}` first"
                ),
            ))
        }
        _ => Ok(()),
    }
}

/// The command line of a process, empty when it has just ended.
fn command_of(pid: i32) -> Result<String, AppError> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!("failed to run ps for pid {pid}: {e}"),
            )
        })?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Whether `pid` is alive and not this process, to which the kernel may have
/// handed a dead daemon's pid.
fn is_another_process(pid: i32) -> bool {
    let is_alive = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    is_alive && u32::try_from(pid) != Ok(std::process::id())
}

/// The recorded pid may have been taken over by any other program.
fn is_daemon_command(command: &str) -> bool {
    command.contains("discord") && command.contains(" daemon start")
}

pub(super) fn already_running(path: &Path) -> AppError {
    let holder = match running_pid(path) {
        Ok(Some(pid)) => format!(" (pid {pid})"),
        _ => String::new(),
    };
    AppError::new(
        ErrorKind::Usage,
        format!("daemon is already running{holder}"),
    )
}

fn parse_pid(contents: &str) -> Option<i32> {
    contents.trim().parse::<i32>().ok().filter(|&p| p > 0)
}

fn io_error(action: &str, path: &Path, e: std::io::Error) -> AppError {
    AppError::new(
        ErrorKind::Internal,
        format!("failed to {action} pidfile {}: {e}", path.display()),
    )
}

/// Test fixture: starts `command` as a stand-in daemon that holds the lock
/// until it exits. The lock belongs to the open file, which the child keeps as
/// its stdin.
#[cfg(test)]
pub(super) fn spawn_holder(
    path: &Path,
    command: &mut std::process::Command,
) -> std::process::Child {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    file.try_lock().unwrap();
    let child = command
        .stdin(std::process::Stdio::from(file.try_clone().unwrap()))
        .spawn()
        .unwrap();
    write!(file, "{}", child.id()).unwrap();
    child
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    struct TempPid(PathBuf);

    impl TempPid {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "areum-discord-pidfile-{}-{label}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir.join("daemon.pid"))
        }

        /// What a daemon that was killed leaves behind: a pid and no lock.
        fn leftover(label: &str, contents: &str) -> Self {
            let pid = Self::new(label);
            std::fs::create_dir_all(pid.0.parent().unwrap()).unwrap();
            std::fs::write(&pid.0, contents).unwrap();
            pid
        }
    }

    impl Drop for TempPid {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn own_pid() -> i32 {
        std::process::id() as i32
    }

    #[test]
    fn nothing_runs_without_a_pidfile() {
        assert_eq!(running_pid(&TempPid::new("missing").0).unwrap(), None);
    }

    #[test]
    fn holder_is_running_until_it_lets_go() {
        let pid = TempPid::new("held");
        let lock = PidfileLock::acquire(&pid.0).unwrap();
        assert_eq!(running_pid(&pid.0).unwrap(), Some(own_pid()));
        drop(lock);
        assert_eq!(running_pid(&pid.0).unwrap(), None);
    }

    #[test]
    fn leftover_pid_now_used_by_another_program_is_not_a_daemon() {
        // Our own pid is alive for certain, but no daemon holds the lock.
        let pid = TempPid::leftover("reused", &own_pid().to_string());

        assert_eq!(running_pid(&pid.0).unwrap(), None);
        let _lock = PidfileLock::acquire(&pid.0).expect("a leftover must not block a start");
        assert_eq!(running_pid(&pid.0).unwrap(), Some(own_pid()));
    }

    #[test]
    fn garbage_or_empty_leftover_is_reclaimed() {
        for contents in ["", "not-a-pid", "999999999999"] {
            let pid = TempPid::leftover("garbage", contents);
            let _lock = PidfileLock::acquire(&pid.0).unwrap();
            assert_eq!(
                running_pid(&pid.0).unwrap(),
                Some(own_pid()),
                "{contents:?}"
            );
        }
    }

    /// Runs with the command line of a daemon until its stdin closes.
    fn spawn_unlocked_daemon() -> std::process::Child {
        Command::new("sh")
            .args(["-c", "read x", "discord", "daemon", "start", "--foreground"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    }

    #[test]
    fn running_daemon_of_a_version_that_does_not_lock_blocks_the_start() {
        let mut old = spawn_unlocked_daemon();
        let pid = TempPid::leftover("unlocked", &old.id().to_string());

        let err = PidfileLock::acquire(&pid.0).unwrap_err();

        assert_eq!(err.kind, ErrorKind::Usage);
        let hint = format!("kill {}", old.id());
        assert!(err.message.contains(&hint), "{}", err.message);
        let recorded = std::fs::read_to_string(&pid.0).unwrap();
        assert_eq!(recorded, old.id().to_string(), "its pid must not be lost");

        old.kill().unwrap();
        old.wait().unwrap();
        PidfileLock::acquire(&pid.0).expect("it is gone");
    }

    #[test]
    fn only_a_positive_number_is_a_pid() {
        assert_eq!(parse_pid(" 42\n"), Some(42));
        // kill(2) signals whole process groups for 0 and negative pids.
        for contents in ["0", "-5", "", "not-a-pid", "999999999999"] {
            assert_eq!(parse_pid(contents), None, "{contents:?}");
        }
    }

    #[test]
    fn killed_holder_is_no_longer_running() {
        let pid = TempPid::new("killed");
        let mut child = spawn_holder(&pid.0, Command::new("sleep").arg("30"));
        assert_eq!(running_pid(&pid.0).unwrap(), Some(child.id() as i32));

        child.kill().unwrap();
        child.wait().unwrap();

        assert_eq!(running_pid(&pid.0).unwrap(), None);
    }

    #[test]
    fn second_acquirer_is_told_a_daemon_is_running() {
        let pid = TempPid::new("second");
        let _lock = PidfileLock::acquire(&pid.0).unwrap();
        let err = PidfileLock::acquire(&pid.0).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Usage);
        assert!(err.message.contains("already running"), "{}", err.message);
    }

    #[test]
    fn only_one_of_two_racing_acquirers_wins() {
        let pid = TempPid::new("race");
        let barrier = std::sync::Barrier::new(2);
        let results: Vec<_> = std::thread::scope(|scope| {
            let racers: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        PidfileLock::acquire(&pid.0)
                    })
                })
                .collect();
            racers.into_iter().map(|r| r.join().unwrap()).collect()
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    }
}
