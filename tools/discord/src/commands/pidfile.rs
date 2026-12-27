//! The daemon's pidfile. The daemon holds an exclusive lock on it for as long
//! as it lives, and the lock, not the recorded pid, says whether it runs: the
//! kernel drops the lock when the process dies, while a pid left behind by a
//! killed daemon may belong to another program by the time it is read.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::common::stderr::print_line;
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
        if let Some(pid) = unlocked_daemon(path)? {
            return Err(unlocked_daemon_running(pid));
        }
        file.set_len(0)
            .and_then(|()| write!(file, "{}", std::process::id()))
            .map_err(|e| io_error("write", path, e))?;
        Ok(Self { file })
    }
}

impl Drop for PidfileLock {
    fn drop(&mut self) {
        if let Err(e) = self.file.set_len(0) {
            print_line(format_args!(
                "daemon: failed to clear the pidfile on exit: {e}"
            ));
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DaemonState {
    Stopped,
    Running(i32),
    /// A daemon of a version that does not lock the pidfile.
    Unlocked(i32),
}

pub(super) fn daemon_state(path: &Path) -> Result<DaemonState, AppError> {
    if let Some(pid) = running_pid(path)? {
        return Ok(DaemonState::Running(pid));
    }
    let Some(unlocked) = unlocked_daemon(path)? else {
        return Ok(DaemonState::Stopped);
    };
    // The pid may be that of a daemon that took the lock in between.
    Ok(match running_pid(path)? {
        Some(pid) => DaemonState::Running(pid),
        None => DaemonState::Unlocked(unlocked),
    })
}

/// The recorded pid when it is a daemon. Only when nobody holds the lock does
/// that mean one that does not lock.
fn unlocked_daemon(path: &Path) -> Result<Option<i32>, AppError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error("read", path, e)),
    };
    match parse_pid(&contents) {
        Some(pid) if is_another_process(pid) && is_daemon(pid)? => Ok(Some(pid)),
        _ => Ok(None),
    }
}

/// Starting beside it would handle every message twice and lose its pid.
pub(super) fn unlocked_daemon_running(pid: i32) -> AppError {
    AppError::new(
        ErrorKind::Usage,
        format!(
            "a daemon of version 0.10.0 or older is still running (pid {pid}); \
             stop it with `kill {pid}` first"
        ),
    )
}

/// Whether `pid` is alive and not this process, to which the kernel may have
/// handed a dead daemon's pid.
fn is_another_process(pid: i32) -> bool {
    let is_alive = unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    is_alive && u32::try_from(pid) != Ok(std::process::id())
}

/// The recorded pid may have been taken over by any other program, which may
/// well name discord in its arguments.
fn is_daemon(pid: i32) -> Result<bool, AppError> {
    let executable = ps_column("comm=", pid)?;
    let command = ps_column("args=", pid)?;
    let name = Path::new(&executable).file_name();
    Ok(name == Some("discord".as_ref()) && command.contains(" daemon start"))
}

/// Empty when the process has just ended.
fn ps_column(column: &str, pid: i32) -> Result<String, AppError> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", column, "-p", &pid.to_string()])
        .output()
        .map_err(|e| {
            AppError::new(
                ErrorKind::Internal,
                format!("failed to run ps for pid {pid}: {e}"),
            )
        })?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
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

    /// An idle process with these arguments, whatever the program is called.
    /// It stops itself rather than waiting for input.
    const IDLE_AS_DAEMON: [&str; 5] = ["-c", "kill -STOP $$", "discord", "daemon", "start"];

    /// Runs `<name> … daemon start` until it is killed.
    struct Program {
        child: std::process::Child,
        link: std::path::PathBuf,
    }

    impl Program {
        fn named(name: &str, dir: &Path) -> Self {
            let link = dir.join(name);
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
            let child = Command::new(&link).args(IDLE_AS_DAEMON).spawn().unwrap();
            Self { child, link }
        }

        fn pid(&self) -> i32 {
            self.child.id() as i32
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_file(&self.link);
        }
    }

    #[test]
    fn running_daemon_of_a_version_that_does_not_lock_blocks_the_start() {
        let pid = TempPid::leftover("unlocked", "");
        let old = Program::named("discord", pid.0.parent().unwrap());
        std::fs::write(&pid.0, old.pid().to_string()).unwrap();

        assert_eq!(
            daemon_state(&pid.0).unwrap(),
            DaemonState::Unlocked(old.pid())
        );
        let err = PidfileLock::acquire(&pid.0).unwrap_err();

        assert_eq!(err.kind, ErrorKind::Usage);
        let hint = format!("kill {}", old.pid());
        assert!(err.message.contains(&hint), "{}", err.message);
        let recorded = std::fs::read_to_string(&pid.0).unwrap();
        assert_eq!(recorded, old.pid().to_string(), "its pid must not be lost");

        drop(old);
        PidfileLock::acquire(&pid.0).expect("it is gone");
    }

    #[test]
    fn other_program_that_took_over_the_pid_does_not_block_the_start() {
        let pid = TempPid::leftover("taken-over", "");
        let other = Program::named("editor", pid.0.parent().unwrap());
        std::fs::write(&pid.0, other.pid().to_string()).unwrap();

        assert_eq!(daemon_state(&pid.0).unwrap(), DaemonState::Stopped);
        PidfileLock::acquire(&pid.0).expect("the daemon that wrote it is gone");
    }

    #[test]
    fn daemon_that_holds_the_lock_is_never_taken_for_an_old_one() {
        let pid = TempPid::leftover("locked", "");
        let link = pid.0.parent().unwrap().join("discord");
        std::os::unix::fs::symlink("/bin/bash", &link).unwrap();
        let mut command = Command::new(&link);
        command.args(IDLE_AS_DAEMON);
        let mut holder = spawn_holder(&pid.0, &mut command);

        let state = daemon_state(&pid.0).unwrap();
        let err = PidfileLock::acquire(&pid.0).unwrap_err();
        holder.kill().unwrap();
        holder.wait().unwrap();
        std::fs::remove_file(&link).unwrap();

        assert_eq!(state, DaemonState::Running(holder.id() as i32));
        assert!(err.message.contains("already running"), "{}", err.message);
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

    #[test]
    fn dead_daemons_pid_handed_to_this_process_is_not_another_daemon() {
        assert!(!is_another_process(own_pid()));
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        assert!(is_another_process(child.id() as i32));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
