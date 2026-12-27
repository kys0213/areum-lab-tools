use std::path::Path;

use crate::common::store::AskStore;
use crate::output::{AppError, ErrorKind, Payload, UnlistenData};

/// Stops taking plain messages as answers to a question, or takes the chat out
/// of an existing thread it answered in. Idempotent; `stopped` says whether
/// plain messages were still coming.
pub(crate) fn run_unlisten(db_path: &Path, message_id: &str) -> Result<Payload, AppError> {
    if message_id.parse::<u64>().is_err() {
        return Err(AppError::new(
            ErrorKind::Usage,
            format!("MESSAGE_ID must be a numeric message or thread id, got {message_id:?}"),
        ));
    }
    let store = AskStore::open(db_path)?;
    let stopped = store.close_question(message_id)? | store.leave_thread(message_id)?;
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
    fn leaves_a_thread_the_chat_only_answered_in() {
        let path = std::env::temp_dir().join(format!(
            "areum-discord-unlisten-thread-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let store = AskStore::open(&path).unwrap();
        store.join_thread("77", "chat-a", &now_rfc3339()).unwrap();

        for stopped in [true, false] {
            let payload = run_unlisten(&path, "77").unwrap();
            assert_eq!(
                payload,
                Payload::Unlisten(UnlistenData {
                    message_id: "77".to_owned(),
                    stopped
                })
            );
        }
        assert_eq!(store.thread_chat("77").unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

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
                .listened_question("c1", &now_rfc3339(), "z9")
                .unwrap()
                .as_deref(),
            Some("10")
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn anything_but_a_message_id_is_a_usage_error() {
        for id in ["", "abc", "-1", "https://discord.com/channels/1/2/3"] {
            let err = run_unlisten(Path::new("/nonexistent/x.db"), id).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Usage, "{id}");
        }
    }
}
