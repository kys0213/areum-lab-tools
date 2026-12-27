use std::path::Path;

use crate::common::store::AskStore;
use crate::output::{AppError, ErrorKind, Payload, UnlistenData};

/// Stops taking plain channel messages as answers to a question. Idempotent;
/// `stopped` says whether it was still collecting them.
pub(crate) fn run_unlisten(db_path: &Path, message_id: &str) -> Result<Payload, AppError> {
    if message_id.is_empty() {
        return Err(AppError::new(
            ErrorKind::Usage,
            "MESSAGE_ID must not be empty",
        ));
    }
    let stopped = AskStore::open(db_path)?.stop_listening(message_id)?;
    Ok(Payload::Unlisten(UnlistenData {
        message_id: message_id.to_owned(),
        stopped,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::time::{now_rfc3339, rfc3339_after_secs};

    #[test]
    fn closes_one_question_and_says_whether_it_was_open() {
        let path =
            std::env::temp_dir().join(format!("areum-discord-unlisten-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let store = AskStore::open(&path).unwrap();
        for question in ["10", "11"] {
            store
                .listen_in_channel("c1", question, &rfc3339_after_secs(60))
                .unwrap();
        }

        for stopped in [true, false] {
            let payload = run_unlisten(&path, "11").unwrap();
            assert_eq!(
                payload,
                Payload::Unlisten(UnlistenData {
                    message_id: "11".to_owned(),
                    stopped
                })
            );
        }

        assert_eq!(
            store
                .listened_question("c1", &now_rfc3339())
                .unwrap()
                .as_deref(),
            Some("10")
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn empty_message_id_is_a_usage_error() {
        let err = run_unlisten(Path::new("/nonexistent/x.db"), "").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Usage);
    }
}
