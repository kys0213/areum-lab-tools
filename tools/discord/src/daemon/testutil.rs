//! Fakes shared by the daemon tests.

use std::cell::RefCell;
use std::collections::VecDeque;

use super::orca_cli::{OrcaCli, OrcaError};

/// Records each orca CLI call and replays scripted outcomes (default: the
/// send landed in a new chat `chat-new`).
pub(super) struct FakeOrca {
    results: RefCell<VecDeque<Result<String, OrcaError>>>,
    pub(super) calls: RefCell<Vec<(Vec<String>, String)>>,
}

impl FakeOrca {
    pub(super) fn new() -> Self {
        Self {
            results: RefCell::new(VecDeque::new()),
            calls: RefCell::new(Vec::new()),
        }
    }

    pub(super) fn then(self, result: Result<String, OrcaError>) -> Self {
        self.script(result);
        self
    }

    pub(super) fn script(&self, result: Result<String, OrcaError>) {
        self.results.borrow_mut().push_back(result);
    }

    /// The `--chat` value of each call, in order.
    pub(super) fn chats(&self) -> Vec<String> {
        self.values_of("--chat")
    }

    /// `option` of each call that has it.
    pub(super) fn values_of(&self, option: &str) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter_map(|(argv, _)| {
                let at = argv.iter().position(|a| a == option)?;
                Some(argv[at + 1].clone())
            })
            .collect()
    }
}

/// `orchestration send --json --full` output naming the receiving chat.
pub(super) fn sent_to(chat: &str) -> Result<String, OrcaError> {
    Ok(format!(
        r#"{{"ok":true,"result":{{"message":{{"id":"msg_1","to_handle":"orca_session_id:{chat}"}}}}}}"#
    ))
}

/// `orchestration request-show --json` output.
pub(super) fn request_is(state: &str) -> Result<String, OrcaError> {
    Ok(format!(
        r#"{{"ok":true,"result":{{"requestId":"r","state":"{state}"}}}}"#
    ))
}

pub(super) fn refused(message: &str) -> Result<String, OrcaError> {
    Err(OrcaError::Refused {
        code: "not_now".to_owned(),
        message: message.to_owned(),
    })
}

pub(super) fn refused_with(code: &str) -> Result<String, OrcaError> {
    Err(OrcaError::Refused {
        code: code.to_owned(),
        message: format!("orca said {code}"),
    })
}

pub(super) fn chat_gone() -> Result<String, OrcaError> {
    refused_with("bot_chat_not_found")
}

pub(super) fn orca_off() -> Result<String, OrcaError> {
    Err(OrcaError::Unreachable("orca is off".to_owned()))
}

impl OrcaCli for &FakeOrca {
    async fn run(&self, argv: &[String], body: &str) -> Result<String, OrcaError> {
        self.calls
            .borrow_mut()
            .push((argv.to_vec(), body.to_owned()));
        self.results
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| sent_to("chat-new"))
    }
}
