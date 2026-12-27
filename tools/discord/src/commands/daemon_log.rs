//! The file a background daemon writes its log to. Nobody sees its terminal,
//! so without it a failure leaves no trace.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::output::{AppError, ErrorKind};

/// Checked when the daemon starts. The larger file is kept once as `.old`.
const MAX_BYTES: u64 = 5 * 1024 * 1024;

pub(super) fn path_beside(pid_path: &Path) -> PathBuf {
    pid_path.with_extension("log")
}

pub(super) fn open(path: &Path) -> Result<File, AppError> {
    let failed = |e: std::io::Error| {
        AppError::new(
            ErrorKind::Internal,
            format!("failed to open daemon log {}: {e}", path.display()),
        )
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_BYTES) {
        std::fs::rename(path, path.with_extension("log.old")).map_err(failed)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .map_err(failed)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(failed)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn log_is_private_appended_to_and_set_aside_when_large() {
        let dir = std::env::temp_dir().join(format!("areum-discord-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = path_beside(&dir.join("daemon.pid"));
        assert_eq!(path, dir.join("daemon.log"));

        for line in ["one\n", "two\n"] {
            open(&path).unwrap().write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        open(&path).unwrap().set_len(MAX_BYTES + 1).unwrap();
        open(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert!(dir.join("daemon.log.old").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
