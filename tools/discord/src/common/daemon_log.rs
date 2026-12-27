//! The file a background daemon writes its log to. Nobody sees its terminal,
//! so without it a failure leaves no trace.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::error::{AppError, ErrorKind};

/// The larger file is kept once as `.old`.
const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub(crate) fn path_beside(pid_path: &Path) -> PathBuf {
    pid_path.with_extension("log")
}

pub(crate) fn open(path: &Path) -> Result<File, AppError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| failed(path, &e))?;
    }
    set_aside_if_large(path)?;
    append_to(path).map_err(|e| failed(path, &e))
}

/// Copies a log that has grown too large to `.old` and empties it in place:
/// the running daemon goes on writing to the file it was started with.
pub(crate) fn set_aside_if_large(path: &Path) -> Result<(), AppError> {
    if !std::fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        return Ok(());
    }
    let old = path.with_extension("log.old");
    let set_aside = || {
        match std::fs::remove_file(&old) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        std::io::copy(&mut File::open(path)?, &mut append_to(&old)?)?;
        OpenOptions::new().write(true).open(path)?.set_len(0)
    };
    set_aside().map_err(|e| failed(path, &e))
}

/// Only this user may read the file. A symbolic link was put there on purpose,
/// so the permissions of what it points to stay as they are.
fn append_to(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    if !std::fs::symlink_metadata(path)?.is_symlink() {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn failed(path: &Path, e: &std::io::Error) -> AppError {
    AppError::new(
        ErrorKind::Internal,
        format!("failed to open daemon log {}: {e}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("areum-discord-log-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn make_readable_by_all(path: &Path) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    #[test]
    fn log_is_appended_to_and_made_private() {
        let dir = temp_dir("append");
        let path = path_beside(&dir.join("daemon.pid"));
        assert_eq!(path, dir.join("daemon.log"));
        std::fs::write(&path, "one\n").unwrap();
        make_readable_by_all(&path);

        open(&path).unwrap().write_all(b"two\n").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        assert_eq!(mode(&path), 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn large_log_is_set_aside_privately_while_its_writer_goes_on() {
        let dir = temp_dir("large");
        let path = dir.join("daemon.log");
        let old = dir.join("daemon.log.old");
        std::fs::write(&old, "older").unwrap();
        make_readable_by_all(&old);
        let mut writer = open(&path).unwrap();
        writer.write_all(b"small\n").unwrap();
        set_aside_if_large(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "older");

        writer.set_len(MAX_BYTES + 1).unwrap();
        set_aside_if_large(&path).unwrap();
        writer.write_all(b"after\n").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        assert_eq!(std::fs::metadata(&old).unwrap().len(), MAX_BYTES + 1);
        assert_eq!(mode(&old), 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn target_of_a_linked_log_keeps_its_permissions() {
        let dir = temp_dir("link");
        let target = dir.join("shared.txt");
        std::fs::write(&target, "").unwrap();
        make_readable_by_all(&target);
        let path = dir.join("daemon.log");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        open(&path).unwrap();

        assert_eq!(mode(&target), 0o644);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
